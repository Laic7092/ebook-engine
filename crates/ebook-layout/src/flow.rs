use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use ebook_ir::{
    Anchor, BorderBox, Break, ComputedStyle, Dir, DirtyBlock, Display, Fit, FontId, Glyph, ImageId,
    ListStyle, NodeId, NodeKind, Op, PointF, RectF, Rotate, Span, TextAlign, TextTransform,
    Unresolved, UnresolvedReason, VerticalAlign, WhiteSpace,
};

use crate::resolve;
use crate::shape::{Cluster, ShapeGlyph};
use crate::stack::{CollapsedMargin, Edges, Stack};
use crate::{LayoutEnv, PageConstraint};

#[derive(Clone, Debug)]
pub(crate) struct LaidRun {
    pub(crate) font: FontId,
    pub(crate) size: f32,
    pub(crate) color: ebook_ir::Rgba8,
    pub(crate) dir: Dir,
    pub(crate) rotate: Rotate,
    pub(crate) origin: PointF,
    pub(crate) glyphs: Span,
    pub(crate) text: String,
    pub(crate) weight: u16,
    pub(crate) style: ebook_ir::FontStyle,
    pub(crate) underline: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct LaidLine {
    pub(crate) y: f32,
    pub(crate) x: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) baseline: f32,
    pub(crate) dir: Dir,
    pub(crate) src: Span,
    pub(crate) anchor: Option<Anchor>,
    pub(crate) glyphs: Span,
    pub(crate) node: NodeId,
    pub(crate) link: Option<String>,
    pub(crate) runs: Vec<LaidRun>,
    /// 两端对齐可以在哪些字形之后加余量，以及那个位置属于哪一档。
    pub(crate) stretch: Vec<StretchSlot>,
    pub(crate) unresolved: Vec<Op>,
    pub(crate) block: u32,
    pub(crate) order: u16,
    pub(crate) len: u16,
    pub(crate) orphans: u16,
    pub(crate) widows: u16,
    pub(crate) force: bool,
    pub(crate) avoid_before: bool,
    pub(crate) avoid_after: bool,
}

/// 两端对齐的一个可加宽位置。
///
/// 分档是 CLREQ §6.2.2.4 的顺序：西文词距排第一档、但每处最多半个字宽；
/// 其余（字间隙、中西间距）是兜底的均排档，不限量。
#[derive(Clone, Copy, Debug)]
pub(crate) struct StretchSlot {
    pub(crate) glyph: u32,
    pub(crate) space: bool,
}

#[derive(Clone)]
pub(crate) enum Item {
    Line(LaidLine),
    Op(Op),
}

/// 一章的块级排版结果。
///
/// 这是引擎的**工作集**，不是 wire 格式：`project` 才把它压成 `LayoutResult`。
/// 章 = 一组按 `rect.y` 排好的块；块自带 items / glyphs / 装饰，块与块之间
/// 只通过高度和顺序相关。于是「重排一个块」和「重排一章」是同一个函数。
#[derive(Clone, Default)]
pub(crate) struct Flow {
    /// 块级排版单元，按 `rect.y` 排序（同 y 父块在前）。
    pub(crate) blocks: Vec<BlockLayout>,
    /// 是否因为 `max_lines` 在断行阶段就停了。组装侧据此只记一条诊断，
    /// 不重复报同一个超限。
    pub(crate) truncated: bool,
    /// 是否因为调用方给的**首屏高度预算**提前停了。`partial` 与 `truncated`
    /// 一起参与「停止产行」的判定，但不产生超限诊断：这是主动要的前缀，
    /// 不是内容放不下。前缀与整章排版逐字节一致（包括最后一行不做均排），
    /// 所以宿主可以先用它画首屏，之后再排整章。
    pub(crate) partial: bool,
    /// 是否在整形前就把超长段落截到了字符上限。`partial` 由高度判定，
    /// 这个由输入长度判定：两者都意味着“这不是整章”。
    pub(crate) text_capped: bool,
}

/// 一个块的排版结果。
///
/// 坐标仍是章内流坐标；glyphs 的 `Span` 只在本块的 `glyphs` 里有效，
/// `project` 拼接时统一加上基址。这是「块」能独立缓存、独立替换的前提。
#[derive(Clone, Default)]
pub(crate) struct BlockLayout {
    pub(crate) node: NodeId,
    pub(crate) rect: RectF,
    pub(crate) anchor: Option<Anchor>,
    /// 这个块子树里排出的行数。
    pub(crate) lines: u32,
    pub(crate) depth: u16,
    pub(crate) items: Vec<Item>,
    pub(crate) glyphs: Vec<Glyph>,
    /// 块级背景/边框，按流顺序排（父块在前、子块在后）。
    pub(crate) decorations: Vec<Op>,
    pub(crate) dirty: Vec<DirtyBlock>,
}

/// 当前正在排的块的工作缓冲。`block()` 进出时与 `FlowCtx` 交换，
/// 所以子块的行/字形不会混进父块的缓冲。
#[derive(Default)]
struct BlockBuf {
    items: Vec<Item>,
    glyphs: Vec<Glyph>,
    decorations: Vec<Op>,
    dirty: Vec<DirtyBlock>,
    lines: u32,
}

impl Flow {
    /// 近似堆占用，只给内存诊断/缓存预算用。
    pub(crate) fn approx_bytes(&self) -> usize {
        use core::mem::size_of;
        let mut bytes = size_of::<Self>() + self.blocks.len() * size_of::<BlockLayout>();
        for block in &self.blocks {
            bytes += block.glyphs.len() * size_of::<Glyph>()
                + block.dirty.len() * size_of::<DirtyBlock>()
                + op_heap_bytes(&block.decorations);
            for item in &block.items {
                bytes += size_of::<Item>();
                if let Item::Line(line) = item {
                    bytes += line.runs.len() * size_of::<LaidRun>()
                        + line.stretch.len() * size_of::<StretchSlot>()
                        + line.link.as_ref().map_or(0, String::len)
                        + line
                            .anchor
                            .as_ref()
                            .map_or(0, |anchor| anchor.path.len() * size_of::<u16>())
                        + op_heap_bytes(&line.unresolved);
                    for run in &line.runs {
                        bytes += run.text.len();
                    }
                }
            }
        }
        bytes
    }
}

fn op_heap_bytes(ops: &[Op]) -> usize {
    use core::mem::size_of;
    ops.iter()
        .map(|op| match op {
            Op::GlyphRun(run) => size_of::<Op>() + run.text.len(),
            Op::Link { href, .. } => size_of::<Op>() + href.len(),
            Op::Clip { ops, .. } => size_of::<Op>() + op_heap_bytes(ops),
            _ => size_of::<Op>(),
        })
        .sum()
}

/// 窗口在文档先序里的位置。用 `[start, end)` 判断一个子树与窗口是否相交：
/// `end <= from_start` 在窗口前，`start >= to_end` 在窗口后。
struct NodeOrder {
    start: Vec<u32>,
    end: Vec<u32>,
    from: u32,
    to: u32,
}

impl NodeOrder {
    fn new(doc: &ebook_ir::StyledDoc, from: NodeId, to: NodeId) -> Option<Self> {
        let n = doc.nodes.len();
        if from as usize >= n || to as usize >= n {
            return None;
        }
        let mut start = alloc::vec![0u32; n];
        let mut end = alloc::vec![0u32; n];
        let mut next = 0u32;
        let mut stack: Vec<(NodeId, bool)> = alloc::vec![(doc.root, false)];
        while let Some((id, exit)) = stack.pop() {
            if exit {
                end[id as usize] = next;
            } else {
                start[id as usize] = next;
                next += 1;
                stack.push((id, true));
                for &kid in doc.kids(id).iter().rev() {
                    stack.push((kid, false));
                }
            }
        }
        let from = start[from as usize];
        let to = end[to as usize];
        // `from` 在 `to` 之后（或两棵子树不相交）不是窗口，按整章处理，
        // 避免宿主传反了只得到一张白屏。
        if from >= to {
            return None;
        }
        Some(Self {
            start,
            end,
            from,
            to,
        })
    }

    fn before(&self, id: NodeId) -> bool {
        self.end[id as usize] <= self.from
    }

    fn after(&self, id: NodeId) -> bool {
        self.start[id as usize] >= self.to
    }
}

#[derive(Clone, Copy, PartialEq)]
enum PieceKind {
    Text,
    Break,
    /// 行内图片：宽度/高度已知时按资源尺寸，未知时留 1em × 1.5em 的占位。
    Image {
        id: ImageId,
        size: Option<ebook_ir::SizeF>,
    },
    /// 注音：`span` 是基文，`rt` 是注音文本；rt 不参与断行宽度。
    Ruby {
        rt: Span,
    },
}

#[derive(Clone, Copy)]
struct Piece {
    style: ComputedStyle,
    span: Span,
    node: NodeId,
    kind: PieceKind,
}

#[derive(Clone, Copy)]
struct Ch {
    c: char,
    off: u32,
    /// 所属内联片段下标。必须是 `u32`：一个块可以有任意多个内联子节点，
    /// `u16` 会在 65536 个片段处回绕，把样式/链接指到错误的片段上。
    piece: u32,
    /// 所属整形簇；换行符没有簇，用 [`NO_CLUSTER`] 标记。
    cluster: u32,
    /// 簇首字符：只有它贡献行宽，也只有它产字形。
    head: bool,
    /// UAX #9 的嵌入级：偶数 LTR、奇数 RTL。
    level: u8,
    /// 行内图片：这个"字符"实际是一个替换元素。
    image: Option<ImageId>,
}

const NO_CLUSTER: u32 = u32::MAX;

/// CSS `tab-size` 的初始值：制表符展开到下一个 8 列制表位。
const TAB_SIZE: usize = 8;

#[derive(Default)]
struct Shaped {
    glyphs: Vec<ShapeGlyph>,
    clusters: Vec<Cluster>,
    /// `shape_run` 的字符起点表，跨 run 复用，避免每条 run 再分配一次。
    starts: Vec<u32>,
}

#[derive(Clone, Copy)]
struct BlockFlow {
    /// 边框盒下方的外边距，交给父级继续折叠。
    bottom: CollapsedMargin,
    empty: bool,
    /// 非空块的边框盒上边（流坐标）。父块用它校准自己的背景/边框起点。
    top: f32,
}

#[derive(Clone, Copy)]
struct LineBoxEntry {
    owner: Option<NodeId>,
    align: VerticalAlign,
    shift: f32,
    top_dist: f32,
    bottom_dist: f32,
}

struct FlowCtx<'a> {
    doc: &'a ebook_ir::StyledDoc,
    env: &'a LayoutEnv<'a>,
    /// 版式档案：断行与标点几何只查这张表，不在这里写任何具体语言。
    typo: &'static crate::typography::Typography,
    content_w: f32,
    /// 章级结果：块列表 + 三个截断标记。
    flow: Flow,
    /// 当前块的缓冲；`block()` 进出时与它交换。
    cur: BlockBuf,
    /// 本章已经产出的行数（跨块累计），`max_lines` 预算只看它。
    total_lines: u32,
    depth: u32,
    next_block: u32,
    /// 本次排版最多产多少行。0 视为不限（默认 `Limits` 已把 0 换成默认值，
    /// 这里再兜一层，防止直接调用 `flow` 的测试传 0）。
    line_limit: u32,
    /// 文档里是否存在任何链接。没有链接时 `line_link` 直接返回，
    /// 不必为每行、每个字符走一遍祖先链。
    has_links: bool,
    /// 块窗口；`None` 是整章。
    window: Option<crate::BlockWindow>,
    order: Option<NodeOrder>,
    /// 首屏高度预算（流坐标上限）。产出越过它就收手，见 [`Flow::partial`]。
    budget: Option<f32>,
    /// 单次 `break_lines` 最多整形的字符数。整段整形/断行本身是 O(段落长)，
    /// 一个几十万字符的单段落光这一项就要几十毫秒；有预算时先只看前缀。
    text_cap: Option<usize>,
}

impl FlowCtx<'_> {
    /// 是否该停止继续产行：行数预算用尽，或者首屏预算已经够一屏。
    fn stopped(&self) -> bool {
        self.flow.truncated || self.flow.partial
    }
}

/// 这个字符是不是“跑完整 bidi 也只会得到 0 级”的类。
///
/// 只放 UAX #9 里确定会被 N1/N2 并进 L 的那些类：L、中性（空白/ON）、
/// 逗号类分隔符（W6 之后也是中性）。数字、RTL、显式控制符都不在内，
/// 它们会把段落交给真正的算法。
#[inline]
fn is_ltr_only(ch: char) -> bool {
    use unicode_bidi::BidiClass;
    matches!(
        unicode_bidi::bidi_class(ch),
        // B/S 是段落/段分隔符：UAX #9 给它们段落级（这里是 0）。
        BidiClass::L | BidiClass::WS | BidiClass::ON | BidiClass::CS | BidiClass::B | BidiClass::S
    )
}

pub(crate) fn flow(
    doc: &ebook_ir::StyledDoc,
    env: &LayoutEnv<'_>,
    c: &PageConstraint,
    max_lines: u32,
    typo: &'static crate::typography::Typography,
    window: Option<crate::BlockWindow>,
    budget: Option<f32>,
    text_cap: Option<usize>,
) -> Flow {
    let content = c.content_size();
    let mut ctx = FlowCtx {
        doc,
        env,
        typo,
        content_w: content.w.max(1.0),
        flow: Flow::default(),
        cur: BlockBuf::default(),
        total_lines: 0,
        depth: 0,
        next_block: 0,
        line_limit: if max_lines == 0 { u32::MAX } else { max_lines },
        has_links: doc.nodes.iter().any(|node| node.link.is_some()),
        window,
        order: window.and_then(|w| NodeOrder::new(doc, w.from, w.to)),
        // 窗口排版已经是独立坐标，预算没有意义；只在整章流上生效。
        budget: if window.is_some() {
            None
        } else {
            budget.filter(|value| value.is_finite() && *value > 0.0)
        },
        text_cap: if window.is_some() { None } else { text_cap },
    };
    let mut y = 0.0;
    let root_w = ctx.content_w;
    // 根块没有兄弟，它的外边距由这里直接结算。
    let root = ctx.edges(doc.root, root_w);
    y += root.top.value();
    let _ = ctx.block(doc.root, 0.0, &mut y, root_w, None);
    if ctx.window.is_some() {
        normalize_window(&mut ctx.flow);
    }
    ctx.flow
        .blocks
        .sort_by(|a, b| a.rect.y.total_cmp(&b.rect.y).then(a.depth.cmp(&b.depth)));
    ctx.flow
}

/// 把窗口坐标平移到 0：窗口从章中间开始时，前面的块没有排版，y 仍带着
/// 祖先的 margin/padding。宿主拿到的 IR 应当是“这一窗从 0 开始”。
fn normalize_window(flow: &mut Flow) {
    let mut base = f32::INFINITY;
    for block in &flow.blocks {
        let top = block.rect.y;
        base = base.min(top);
        for item in &block.items {
            base = base.min(top + item_y(item));
        }
        for op in &block.decorations {
            base = base.min(top + op_y(op));
        }
        for dirty in &block.dirty {
            base = base.min(dirty.rect.y);
        }
    }
    if !base.is_finite() || base == 0.0 {
        return;
    }
    // 块内坐标是相对 `rect.y` 的，只平移块本身；items/decorations 不动。
    for block in &mut flow.blocks {
        block.rect.y -= base;
        for dirty in &mut block.dirty {
            dirty.rect.y -= base;
        }
    }
}

fn item_y(item: &Item) -> f32 {
    match item {
        Item::Line(line) => line.y,
        Item::Op(op) => op_y(op),
    }
}

pub(crate) fn shift_items(items: &mut [Item], dy: f32) {
    for item in items {
        match item {
            Item::Line(line) => {
                line.y += dy;
                line.baseline += dy;
                for run in &mut line.runs {
                    run.origin.y += dy;
                }
                for op in &mut line.unresolved {
                    shift_op(op, dy);
                }
            }
            Item::Op(op) => shift_op(op, dy),
        }
    }
}

pub(crate) fn shift_op(op: &mut Op, dy: f32) {
    match op {
        Op::GlyphRun(run) => run.origin.y += dy,
        Op::Rect { rect, .. }
        | Op::Image { rect, .. }
        | Op::Unresolved(Unresolved { rect, .. }) => rect.y += dy,
        Op::Border(border) => border.rect.y += dy,
        Op::Link { rect, .. } => rect.y += dy,
        Op::Clip { rect, ops } => {
            rect.y += dy;
            for op in ops {
                shift_op(op, dy);
            }
        }
    }
}

pub(crate) fn op_y(op: &Op) -> f32 {
    match op {
        Op::GlyphRun(run) => run.origin.y,
        Op::Rect { rect, .. }
        | Op::Image { rect, .. }
        | Op::Unresolved(Unresolved { rect, .. }) => rect.y,
        Op::Border(border) => border.rect.y,
        Op::Link { rect, .. } => rect.y,
        Op::Clip { rect, .. } => rect.y,
    }
}

/// 图片尺寸 = 显式 width/height，缺一项时按固有宽高比补齐；都没有就用固有尺寸。
/// 显式百分比以容器宽度为基准，没有被显式尺寸覆盖的那一维再按比例推出来。
fn resolve_image_size(
    intrinsic: Option<ebook_ir::SizeF>,
    style: &ComputedStyle,
    avail_w: f32,
) -> Option<ebook_ir::SizeF> {
    let em = style.font.size;
    let w = style.width.resolve(avail_w, em);
    // A percentage height has no definite containing height here (the block's
    // height is auto), and CSS says it then computes to auto: use the image's
    // own ratio instead of a zero-size box. Calibre writes `height: 96%;
    // width: auto` on whole-page images, which would otherwise render blank.
    let h = match style.height {
        ebook_ir::Len::Pct(_) => None,
        height => height.resolve(0.0, em),
    };
    let size = match (w, h) {
        (Some(w), Some(h)) => ebook_ir::SizeF::new(w, h),
        (Some(w), None) => {
            let s = intrinsic?;
            if s.w <= 0.0 || !w.is_finite() {
                return None;
            }
            ebook_ir::SizeF::new(w, s.h * w / s.w)
        }
        (None, Some(h)) => {
            let s = intrinsic?;
            if s.h <= 0.0 || !h.is_finite() {
                return None;
            }
            ebook_ir::SizeF::new(s.w * h / s.h, h)
        }
        (None, None) => intrinsic?,
    };
    (size.w.is_finite() && size.h.is_finite() && size.w >= 0.0 && size.h >= 0.0).then_some(size)
}

/// 只缩不放：宽度超过 `max_w` 时等比缩到 `max_w`。高度跟随宽高比。
fn fit_width(size: ebook_ir::SizeF, max_w: f32) -> ebook_ir::SizeF {
    if max_w > 0.0 && size.w.is_finite() && size.w > max_w {
        let scale = max_w / size.w;
        ebook_ir::SizeF::new(max_w, (size.h * scale).max(1.0))
    } else {
        size
    }
}

/// 段落末行是不是「孤字」（CLREQ §7.1.2）：只有一个字，或一个字加标点。
///
/// 只看首簇（`head`），台面文字不算；第二个及之后的簇必须是标点。
fn is_single_char_orphan(line: &[Ch], table: &crate::typography::PunctTable) -> bool {
    let mut heads = 0usize;
    for ch in line {
        if !ch.head || ch.c == ' ' {
            continue;
        }
        heads += 1;
        if heads == 1 {
            continue;
        }
        if heads > 2 || crate::punct::class_of(table, ch.c) == crate::punct::PunctClass::None {
            return false;
        }
    }
    heads == 1 || heads == 2
}

impl<'a> FlowCtx<'a> {
    fn is_inline_node(&self, id: NodeId) -> bool {
        let node = self.doc.node(id);
        node.kind.is_text() || node.style.is_inline()
    }

    fn text_is_collapsible_blank(&self, id: NodeId) -> bool {
        let node = self.doc.node(id);
        let NodeKind::Text(span) = node.kind else {
            return false;
        };
        if !matches!(
            node.style.text.white_space,
            WhiteSpace::Normal | WhiteSpace::Nowrap
        ) {
            return false;
        }
        self.doc
            .text_of(span)
            .chars()
            .all(|c| matches!(c, ' ' | '\n' | '\r' | '\t'))
    }

    /// 只读样式与树，算出一个块对兄弟堆叠贡献的外边距。
    ///
    /// 和排版走同一套折叠规则，但不整形、不产出任何东西，所以父块可以在
    /// 放下一个块之前调用它。`block()` 因此不再接收上一个兄弟的 margin。
    fn edges(&self, id: NodeId, avail_w: f32) -> Edges {
        self.edges_at(id, avail_w, 0)
    }

    fn edges_at(&self, id: NodeId, avail_w: f32, depth: u32) -> Edges {
        // 和 `block()` 的深度上限保持一致：过深的子树不会被排版，这里也
        // 不再往下走，避免样式遍历比排版本身还深。
        if depth > 128 {
            return Edges {
                top: CollapsedMargin::ZERO,
                bottom: CollapsedMargin::ZERO,
                through: true,
            };
        }
        let node = self.doc.node(id);
        let style = node.style;
        let em = style.font.size;
        let margin = resolve::margins(&style.margin, avail_w, em);
        let padding = resolve::sides(&style.padding, avail_w, em);
        let border = resolve::sides(&style.border.width, avail_w, em);
        let can_top = border.top <= 0.0 && padding.top <= 0.0;
        let can_bottom = border.bottom <= 0.0 && padding.bottom <= 0.0 && style.height.is_auto();
        let inner_w = match style.width.resolve(avail_w, em) {
            Some(w) => w.max(0.0),
            None => (avail_w - margin.horizontal() - border.horizontal() - padding.horizontal())
                .max(0.0),
        };

        let own_bottom = CollapsedMargin::new(margin.bottom);
        let mut top = CollapsedMargin::new(margin.top);
        let mut pending = CollapsedMargin::ZERO;
        let mut any = false;
        let mut first = true;

        match &node.kind {
            NodeKind::Element(_) => {
                for index in 0..node.child_len {
                    let kid = self.doc.children[(node.first_child + index) as usize];
                    let kid_node = self.doc.node(kid);
                    if kid_node.style.display == Display::None {
                        continue;
                    }
                    if self.is_inline_node(kid) {
                        if self.text_is_collapsible_blank(kid)
                            || matches!(kid_node.kind, NodeKind::LineBreak)
                        {
                            continue;
                        }
                        if first && can_top {
                            top = top.merge(pending);
                        }
                        pending = CollapsedMargin::ZERO;
                        any = true;
                        first = false;
                        continue;
                    }
                    let e = self.edges_at(kid, inner_w, depth + 1);
                    if e.through {
                        pending = pending.merge(e.top);
                        continue;
                    }
                    if first && can_top {
                        top = top.merge(pending).merge(e.top);
                    }
                    pending = e.bottom;
                    any = true;
                    first = false;
                }
            }
            NodeKind::Text(_) => any = !self.text_is_collapsible_blank(id),
            NodeKind::Image(_) | NodeKind::Ruby { .. } => any = true,
            NodeKind::LineBreak => {}
        }

        if !any {
            if can_top {
                top = top.merge(pending);
                pending = CollapsedMargin::ZERO;
            }
            let bottom = if can_bottom {
                pending.merge(own_bottom)
            } else {
                own_bottom
            };
            if can_top && can_bottom {
                let group = top.merge(bottom);
                return Edges {
                    top: group,
                    bottom: group,
                    through: true,
                };
            }
            return Edges {
                top,
                bottom,
                through: false,
            };
        }
        let bottom = if can_bottom {
            pending.merge(own_bottom)
        } else {
            own_bottom
        };
        Edges {
            top,
            bottom,
            through: false,
        }
    }

    fn block(
        &mut self,
        id: NodeId,
        x: f32,
        y: &mut f32,
        avail_w: f32,
        list_pos: Option<u16>,
    ) -> BlockFlow {
        // 窗口外的块不排版、不推进 y、不产生装饰。祖先块仍会进入，因为
        // 目标块在它的子树里；只有完全在窗口前/后的子树才整棵跳过。
        if let Some(order) = &self.order {
            if order.before(id) || order.after(id) {
                return BlockFlow {
                    bottom: CollapsedMargin::ZERO,
                    empty: true,
                    top: *y,
                };
            }
        }
        self.depth += 1;
        if self.depth > 128 {
            self.depth -= 1;
            return BlockFlow {
                bottom: CollapsedMargin::ZERO,
                empty: true,
                top: *y,
            };
        }
        // 行数/首屏预算用尽：不再往下排，也不改动 `y`；返回空块让上层收尾。
        if self.stopped() {
            self.depth -= 1;
            return BlockFlow {
                bottom: CollapsedMargin::ZERO,
                empty: true,
                top: *y,
            };
        }
        let node = self.doc.node(id);
        // 本块的工作缓冲与父块隔离：进出时交换，子块的行/字形不会混进这里。
        let outer = core::mem::take(&mut self.cur);
        let blocks_before = self.flow.blocks.len();
        let style = node.style;
        let kind = node.kind.clone();
        let em = style.font.size;
        let margin = resolve::margins(&style.margin, avail_w, em);
        let padding = resolve::sides(&style.padding, avail_w, em);
        let border = resolve::sides(&style.border.width, avail_w, em);
        let can_collapse_top = border.top <= 0.0 && padding.top <= 0.0;
        let can_collapse_bottom =
            border.bottom <= 0.0 && padding.bottom <= 0.0 && style.height.is_auto();
        // `y` 进来时已经是边框盒上边：外边距由父级的 `Stack` 结算过了。
        let mut box_top = *y;
        let mut stack = Stack::new(*y + border.top + padding.top);
        let inner_x = x + margin.left + border.left + padding.left;
        let inner_w = match style.width.resolve(avail_w, em) {
            Some(w) => w.max(0.0),
            None => (avail_w - margin.horizontal() - border.horizontal() - padding.horizontal())
                .max(0.0),
        };
        let mut content_empty = true;
        // 先把装饰占位放进 `decorations`，保持父块在前、子块在后；块结束后
        // 才知道边框盒的实际高度，再回填同一批下标。
        let decoration_start = self.cur.decorations.len();
        if let Some(color) = style.background {
            self.cur.decorations.push(Op::Rect {
                rect: RectF::ZERO,
                color,
            });
        }
        let has_border =
            border.top > 0.0 || border.right > 0.0 || border.bottom > 0.0 || border.left > 0.0;
        if has_border {
            self.cur.decorations.push(Op::Border(BorderBox {
                rect: RectF::ZERO,
                width: border,
                color: style.border.color,
            }));
        }

        let items_before = self.cur.items.len();
        match kind {
            NodeKind::Text(_) => {
                let before = self.cur.items.len();
                self.inline_from(&[id], inner_x, &mut stack.y, inner_w, style);
                if self.cur.items.len() > before {
                    content_empty = false;
                }
            }
            NodeKind::LineBreak => {}
            NodeKind::Image(img) => {
                self.image(id, img, style, inner_x, &mut stack.y, inner_w);
                content_empty = false;
            }
            NodeKind::Ruby { base, rt } => {
                let mut pieces = Vec::new();
                pieces.push(Piece {
                    style,
                    span: base,
                    node: id,
                    kind: PieceKind::Ruby { rt },
                });
                let before = self.cur.items.len();
                self.break_lines(&pieces, inner_x, &mut stack.y, inner_w, style);
                if self.cur.items.len() > before {
                    content_empty = false;
                }
            }
            NodeKind::Element(_) => {
                let child_len = node.child_len;
                let first_child = node.first_child;
                let mut buf: Vec<NodeId> = Vec::new();
                let mut list_seen = 0u16;
                let mut first = true;
                for index in 0..child_len {
                    if self.stopped() {
                        break;
                    }
                    let kid = self.doc.children[(first_child + index) as usize];
                    let kid_style = self.doc.node(kid).style;
                    if kid_style.display == Display::None {
                        continue;
                    }
                    if self.is_inline_node(kid) {
                        buf.push(kid);
                        continue;
                    }
                    // 列表项在兄弟里的序号：只在直接父元素里数，`<li>` 之外的
                    // 块不参与，所以嵌套列表各数各的。
                    let list_pos = if kid_style.display == Display::ListItem {
                        list_seen = list_seen.saturating_add(1);
                        Some(list_seen)
                    } else {
                        None
                    };
                    if !buf.is_empty() {
                        let saved = stack.pending;
                        let dy = stack.settle();
                        let before = self.cur.items.len();
                        self.inline_from(&buf, inner_x, &mut stack.y, inner_w, style);
                        if self.cur.items.len() > before {
                            content_empty = false;
                            first = false;
                        } else {
                            stack.undo(dy, saved);
                        }
                        buf.clear();
                    }
                    let e = self.edges(kid, inner_w);
                    if e.through {
                        // 没有边框盒，上下外边距直接折进待结算组。首个子块
                        // 的上边距已经算在本块边框盒外，不再重复。
                        if !(first && can_collapse_top) {
                            stack.pending = stack.pending.merge(e.top);
                        }
                        continue;
                    }
                    let saved = stack.pending;
                    let gap = if first && can_collapse_top {
                        // 首个子块的上边距和本块的上边距一起折到边框盒外，
                        // 边框盒已经由父级放在那里，这里不再留缝。
                        CollapsedMargin::ZERO
                    } else {
                        saved.merge(e.top)
                    };
                    stack.pending = CollapsedMargin::ZERO;
                    stack.y += gap.value();
                    let mut pos = stack.y;
                    let child = self.block(kid, inner_x, &mut pos, inner_w, list_pos);
                    if child.empty {
                        // 预算/窗口把这一块整棵跳过了：游标退回，外边距并回
                        // 待结算组，交给下一个兄弟。
                        stack.y -= gap.value();
                        stack.pending = saved.merge(e.top).merge(child.bottom);
                    } else {
                        stack.y = pos;
                        stack.pending = child.bottom;
                        if content_empty {
                            box_top = child.top;
                        }
                        content_empty = false;
                        first = false;
                    }
                }
                if !buf.is_empty() && !self.stopped() {
                    let saved = stack.pending;
                    let dy = stack.settle();
                    let before = self.cur.items.len();
                    self.inline_from(&buf, inner_x, &mut stack.y, inner_w, style);
                    if self.cur.items.len() > before {
                        content_empty = false;
                    } else {
                        stack.undo(dy, saved);
                    }
                }
            }
        }

        if !content_empty && style.display == Display::ListItem {
            if let (Some(ordinal), Some(list)) = (list_pos, style.list) {
                self.list_marker(items_before, ordinal, list, style);
            }
        }

        let empty =
            content_empty && can_collapse_top && can_collapse_bottom && style.height.is_auto();
        if empty {
            self.cur.decorations.truncate(decoration_start);
            // `y` 不动：空块没有边框盒，父级不会推进游标。
            let carried = CollapsedMargin::new(margin.top)
                .merge(stack.pending)
                .add(margin.bottom);
            self.depth -= 1;
            self.cur = outer;
            return BlockFlow {
                bottom: carried,
                empty: true,
                top: box_top,
            };
        }

        let bottom = if can_collapse_bottom {
            stack.pending.add(margin.bottom)
        } else {
            stack.settle();
            CollapsedMargin::new(margin.bottom)
        };
        *y = stack.y + border.bottom + padding.bottom;

        // 边框盒 = 内容区 + padding + border；背景按 CSS 默认的
        // `background-clip: border-box` 铺满整个边框盒。
        let border_rect = RectF::new(
            x + margin.left,
            box_top,
            (inner_w + padding.horizontal() + border.horizontal()).max(0.0),
            (*y - box_top).max(0.0),
        );
        let mut next = decoration_start;
        if style.background.is_some() {
            if let Some(Op::Rect { rect, .. }) = self.cur.decorations.get_mut(next) {
                *rect = border_rect;
            }
            next += 1;
        }
        if has_border {
            if let Some(Op::Border(border_box)) = self.cur.decorations.get_mut(next) {
                border_box.rect = border_rect;
            }
        }

        let first_anchor = node
            .src
            .clone()
            .or_else(|| {
                self.cur.items[items_before..]
                    .iter()
                    .find_map(|item| match item {
                        Item::Line(line) => line.anchor.clone(),
                        Item::Op(_) => None,
                    })
            })
            .or_else(|| {
                self.flow.blocks[blocks_before..]
                    .iter()
                    .find(|block| block.depth as u32 == self.depth + 1)
                    .and_then(|block| block.anchor.clone())
            });
        let depth = self.depth.min(u16::MAX as u32) as u16;
        let mut mine = core::mem::replace(&mut self.cur, outer);
        // 块内坐标改为相对 `box_top`：这样同一个块可以放到任意 y，
        // 缓存/复用只需要平移 `rect.y`，不必重排。
        shift_items(&mut mine.items, -box_top);
        for op in &mut mine.decorations {
            shift_op(op, -box_top);
        }
        let child_lines: u32 = self.flow.blocks[blocks_before..]
            .iter()
            .filter(|block| block.depth == depth + 1)
            .map(|block| block.lines)
            .sum();
        self.flow.blocks.push(BlockLayout {
            node: id,
            rect: border_rect,
            anchor: first_anchor,
            lines: mine.lines.saturating_add(child_lines),
            depth,
            items: mine.items,
            glyphs: mine.glyphs,
            decorations: mine.decorations,
            dirty: mine.dirty,
        });

        self.depth -= 1;
        BlockFlow {
            bottom,
            empty: false,
            top: box_top,
        }
    }

    /// 列表 marker：`•` 或 `1.`，画在第一行的内容起点外侧。
    ///
    /// marker 不属于原文，所以自成一个 `LaidRun`、不并进 `LineBox.glyphs`：
    /// 选区、复制、命中都不会把序号当成正文。宽度用同一套 `shape` 量，字体
    /// 缺 `•` 时退到 `·` / `*` / `-`，再缺就干脆不画。
    fn list_marker(&mut self, from: usize, ordinal: u16, list: ListStyle, style: ComputedStyle) {
        let Some(index) = self.cur.items[from..]
            .iter()
            .position(|item| matches!(item, Item::Line(_)))
            .map(|offset| from + offset)
        else {
            return;
        };
        let (line_x, line_w, baseline, dir) = match &self.cur.items[index] {
            Item::Line(line) => (line.x, line.w, line.baseline, line.dir),
            _ => return,
        };
        let text = if list.ordered {
            format!(
                "{}. ",
                list.start.saturating_add(ordinal).saturating_sub(1).max(1)
            )
        } else {
            let bullet = ['\u{2022}', '\u{00B7}', '*', '-'].into_iter().find(|ch| {
                let font = self.env.font_for(&style.font, *ch);
                self.env.measurer.covers(*ch, font)
            });
            let Some(bullet) = bullet else {
                return;
            };
            let mut text = String::new();
            text.push(bullet);
            text.push(' ');
            text
        };
        let Some(first) = text.chars().next() else {
            return;
        };
        let font = self.env.font_for(&style.font, first);
        if !self.env.measurer.covers(first, font) {
            return;
        }
        let mut shaped: Vec<ShapeGlyph> = Vec::new();
        let advance = self
            .env
            .measurer
            .shape(&text, font, style.font.size, &mut shaped);
        if shaped.is_empty() {
            return;
        }
        let gap = (style.font.size * 0.35).max(2.0);
        let origin_x = if dir == Dir::Rtl {
            line_x + line_w + gap
        } else {
            line_x - gap - advance
        };
        let glyph_start = self.cur.glyphs.len() as u32;
        for glyph in shaped {
            self.cur.glyphs.push(Glyph {
                gid: glyph.gid,
                dx: glyph.dx,
                // marker 不在原文里，`ch` 没有意义；不出现在 `LineBox.glyphs` 区间。
                dy: 0.0,
                ch: 0,
            });
        }
        let run = LaidRun {
            font,
            size: style.font.size,
            color: style.color,
            dir: Dir::Ltr,
            rotate: Rotate::None,
            origin: PointF::new(origin_x, baseline),
            glyphs: Span::new(glyph_start, self.cur.glyphs.len() as u32 - glyph_start),
            text,
            weight: style.font.weight,
            style: style.font.style,
            underline: false,
        };
        if let Item::Line(line) = &mut self.cur.items[index] {
            // 先画 marker，再画正文：marker 永远在内容外侧。
            line.runs.insert(0, run);
        }
    }

    fn image(
        &mut self,
        node: NodeId,
        img: ImageId,
        style: ComputedStyle,
        x: f32,
        y: &mut f32,
        avail_w: f32,
    ) {
        let em = style.font.size;
        let margin = resolve::margins(&style.margin, avail_w, em);
        // 只缩不放：图片固有宽度超过容器时等比缩到容器内，避免窄屏（手机）
        // 上只能看到左边一小块。显式 width/height 同样受这个上限约束，
        // 阅读器普遍按「适配页宽」处理。
        let fit_w = (avail_w - margin.horizontal()).max(1.0);
        let size = self
            .image_size(img, &style, avail_w)
            .map(|s| fit_width(s, fit_w));
        let rect = match size {
            Some(s) => RectF::new(x + margin.left, *y, s.w, s.h),
            None => RectF::new(x + margin.left, *y, avail_w.max(1.0), em * 1.5),
        };
        match size {
            Some(_) => self.cur.items.push(Item::Op(Op::Image {
                id: img,
                rect,
                fit: Fit::Contain,
            })),
            None => {
                self.cur.items.push(Item::Op(Op::Unresolved(Unresolved {
                    node,
                    rect,
                    reason: UnresolvedReason::ImagePending,
                })));
                self.cur.dirty.push(DirtyBlock {
                    node,
                    rect,
                    reason: UnresolvedReason::ImagePending,
                });
            }
        }
        *y += rect.h + margin.bottom;
    }

    fn image_size(
        &self,
        img: ImageId,
        style: &ComputedStyle,
        avail_w: f32,
    ) -> Option<ebook_ir::SizeF> {
        let intrinsic = self
            .doc
            .images
            .get(img as usize)
            .and_then(|m| m.size)
            .or_else(|| self.env.resources.image_size(img));
        resolve_image_size(intrinsic, style, avail_w)
    }

    /// 行内图片尺寸：显式宽高 > 文档里的固有尺寸 > 资源查询，都没有就是未知。
    /// 和块级图片一样，超过行宽时等比缩小。
    fn inline_image_size(
        &self,
        img: ImageId,
        style: &ComputedStyle,
        avail_w: f32,
    ) -> Option<ebook_ir::SizeF> {
        let intrinsic = self
            .doc
            .images
            .get(img as usize)
            .and_then(|m| m.size)
            .or_else(|| self.env.resources.image_size(img));
        resolve_image_size(intrinsic, style, avail_w).map(|s| fit_width(s, avail_w))
    }

    fn inline_from(
        &mut self,
        nodes: &[NodeId],
        x: f32,
        y: &mut f32,
        w: f32,
        container: ComputedStyle,
    ) {
        let mut pieces = Vec::new();
        for &id in nodes {
            self.collect(id, w, &mut pieces);
        }
        if pieces.is_empty() {
            return;
        }
        self.break_lines(&pieces, x, y, w, container);
    }

    fn collect(&self, id: NodeId, avail_w: f32, out: &mut Vec<Piece>) {
        let node = self.doc.node(id);
        if node.style.display == Display::None {
            return;
        }
        match node.kind {
            NodeKind::Text(span) => out.push(Piece {
                style: node.style,
                span,
                node: id,
                kind: PieceKind::Text,
            }),
            NodeKind::LineBreak => out.push(Piece {
                style: node.style,
                span: Span::EMPTY,
                node: id,
                kind: PieceKind::Break,
            }),
            NodeKind::Image(img) => out.push(Piece {
                style: node.style,
                span: Span::EMPTY,
                node: id,
                kind: PieceKind::Image {
                    id: img,
                    size: self.inline_image_size(img, &node.style, avail_w),
                },
            }),
            NodeKind::Ruby { base, rt } => out.push(Piece {
                style: node.style,
                span: base,
                node: id,
                kind: PieceKind::Ruby { rt },
            }),
            NodeKind::Element(_) => {
                let child_len = node.child_len;
                let first_child = node.first_child;
                for i in 0..child_len {
                    let kid = self.doc.children[(first_child + i) as usize];
                    self.collect(kid, avail_w, out);
                }
            }
        }
    }

    /// 把一个字符按 `text-transform` 展开成若干 `Ch`，返回实际写入数量。
    fn push_ch(out: &mut Vec<Ch>, pi: usize, c: char, off: u32, transform: TextTransform) -> usize {
        let before = out.len();
        let mut push = |c: char| {
            out.push(Ch {
                c,
                off,
                piece: pi as u32,
                cluster: NO_CLUSTER,
                head: true,
                level: 0,
                image: None,
            });
        };
        match transform {
            TextTransform::None => push(c),
            TextTransform::Uppercase => {
                for t in c.to_uppercase() {
                    push(t);
                }
            }
            TextTransform::Lowercase => {
                for t in c.to_lowercase() {
                    push(t);
                }
            }
        }
        out.len() - before
    }

    fn flatten(&mut self, pieces: &[Piece], out: &mut Vec<Ch>) {
        // 折叠状态跨 piece 保留：CSS 的空白折叠不受内联元素边界影响，
        // 前一个 piece 行尾的空格会让后一个 piece 行首的空格继续被折叠。
        let mut prev_space = true;
        // 制表位按当前行已有多少列计算；硬换行与 <br> 复位，图片也算一列。
        let mut col = 0usize;
        for (pi, piece) in pieces.iter().enumerate() {
            // 首屏预算：展开本身也是 O(文本长度)。一个几十万字符的单段落
            // 在整形之前先在这里收手，够一屏就够了。
            if self.text_cap.is_some_and(|cap| out.len() >= cap) {
                self.flow.text_capped = true;
                return;
            }
            match piece.kind {
                PieceKind::Break => {
                    out.push(Ch {
                        c: '\n',
                        off: 0,
                        piece: pi as u32,
                        cluster: NO_CLUSTER,
                        head: true,
                        level: 0,
                        image: None,
                    });
                    prev_space = false;
                    col = 0;
                }
                PieceKind::Image { id, .. } => {
                    out.push(Ch {
                        c: '\u{FFFC}',
                        off: 0,
                        piece: pi as u32,
                        cluster: NO_CLUSTER,
                        head: true,
                        level: 0,
                        image: Some(id),
                    });
                    prev_space = false;
                    col = col.saturating_add(1);
                }
                PieceKind::Text | PieceKind::Ruby { .. } => {
                    let text = self.doc.text_of(piece.span);
                    let white_space = piece.style.text.white_space;
                    // PreWrap 与 BreakSpaces 在这里都保留空格并允许软换行。
                    // 规范差异有两点：BreakSpaces 的行末空格不悬挂、也不裁掉，
                    // 且每个空格之后都是断行机会。当前实现从简：UAX #14 的
                    // Space 规则本来就在空格后给断点，`emit_line` 也不裁剪行末
                    // 空格，所以两者共享同一条路径，没有额外的悬挂宽度调整。
                    // Normal / Nowrap / PreLine 折叠空格序列。
                    let collapse_spaces = matches!(
                        white_space,
                        WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine
                    );
                    // Normal / Nowrap 之外的模式都把换行保留成硬换行。
                    let preserve_breaks =
                        !matches!(white_space, WhiteSpace::Normal | WhiteSpace::Nowrap);
                    // pre 系模式按 tab-size 展开；Normal / Nowrap 折成一个空格。
                    let expand_tabs = preserve_breaks;
                    let transform = piece.style.text.transform;
                    let mut it = text.char_indices().peekable();
                    while let Some((off, mut raw)) = it.next() {
                        if self.text_cap.is_some_and(|cap| out.len() >= cap) {
                            self.flow.text_capped = true;
                            return;
                        }
                        // CRLF / 单独的 CR 都算一个硬换行；Normal / Nowrap 下
                        // 仍然折成一个空格，与改动前一致。
                        if raw == '\r' {
                            if matches!(it.peek(), Some((_, '\n'))) {
                                it.next();
                            }
                            raw = '\n';
                        }
                        match raw {
                            '\n' => {
                                if preserve_breaks {
                                    // 断行循环已经把 '\n' 当硬换行，这里只负责保留它。
                                    Self::push_ch(out, pi, '\n', off as u32, transform);
                                    prev_space = true;
                                    col = 0;
                                } else if !prev_space {
                                    Self::push_ch(out, pi, ' ', off as u32, transform);
                                    prev_space = true;
                                    col = col.saturating_add(1);
                                }
                            }
                            '\t' => {
                                if expand_tabs {
                                    let count = TAB_SIZE - col % TAB_SIZE;
                                    for _ in 0..count {
                                        Self::push_ch(out, pi, ' ', off as u32, transform);
                                    }
                                    col = col.saturating_add(count);
                                    prev_space = true;
                                } else if !prev_space {
                                    Self::push_ch(out, pi, ' ', off as u32, transform);
                                    prev_space = true;
                                    col = col.saturating_add(1);
                                }
                            }
                            ' ' if collapse_spaces => {
                                if !prev_space {
                                    Self::push_ch(out, pi, ' ', off as u32, transform);
                                    prev_space = true;
                                    col = col.saturating_add(1);
                                }
                            }
                            c => {
                                let count = Self::push_ch(out, pi, c, off as u32, transform);
                                prev_space = c == ' ';
                                col = col.saturating_add(count);
                            }
                        }
                    }
                }
            }
        }
    }

    fn font_for(&self, ch: &Ch, pieces: &[Piece]) -> FontId {
        let style = &pieces[ch.piece as usize].style;
        self.env.font_for(&style.font, ch.c)
    }

    /// 按"同字体同字号"分组整形，字距/词距在整形之后叠加。
    ///
    /// 分组键是 `(piece, font, covers)`：同一段文本里字体切换、缺字都会切开 run，
    /// 后面的断行与绘制都直接复用这里的簇宽，保证量到的和画出来的是一份数据。
    fn shape_chars(&self, pieces: &[Piece], chars: &mut [Ch], shaped: &mut Shaped) {
        let _shape = ebook_ir::perf::scope(ebook_ir::perf::Phase::Shape);
        // 每条 run 都要拼一次文本、记两张大表；这些缓冲按 run 复用，
        // 不在热路径上反复分配。
        let mut text = String::new();
        let mut abs: Vec<u32> = Vec::new();
        let mut map: Vec<u32> = Vec::new();
        let mut spacing: Vec<f32> = Vec::new();
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i].c == '\n' {
                chars[i].cluster = NO_CLUSTER;
                chars[i].head = true;
                i += 1;
                continue;
            }
            if chars[i].image.is_some() {
                // 行内图片是一个原子替换元素：一个簇、没有字形、宽度就是它的宽度。
                let style = pieces[chars[i].piece as usize].style;
                let em = style.font.size;
                let width = match pieces[chars[i].piece as usize].kind {
                    PieceKind::Image { size, .. } => size.map(|s| s.w).unwrap_or(em),
                    _ => em,
                };
                let advance = width.max(0.0);
                shaped.clusters.push(Cluster {
                    glyph_start: shaped.glyphs.len() as u32,
                    glyph_len: 0,
                    advance,
                    ch: 0,
                    gap: 0.0,
                });
                let cluster = (shaped.clusters.len() - 1) as u32;
                chars[i].cluster = cluster;
                chars[i].head = true;
                i += 1;
                continue;
            }
            let piece_id = chars[i].piece;
            let style = pieces[piece_id as usize].style;
            let font = self.font_for(&chars[i], pieces);
            let covered = self.env.measurer.covers(chars[i].c, font);
            let level = chars[i].level;
            let mut j = i + 1;
            while j < chars.len()
                && chars[j].c != '\n'
                && chars[j].piece == piece_id
                && chars[j].level == level
            {
                let next = self.font_for(&chars[j], pieces);
                if next != font || self.env.measurer.covers(chars[j].c, next) != covered {
                    break;
                }
                j += 1;
            }

            text.clear();
            abs.clear();
            for ch in &chars[i..j] {
                text.push(ch.c);
                abs.push(pieces[ch.piece as usize].span.start + ch.off);
            }

            let base = shaped.clusters.len() as u32;
            map.clear();
            if covered {
                crate::shape::shape_run(
                    self.env.measurer,
                    font,
                    style.font.size,
                    &text,
                    &abs,
                    &mut shaped.glyphs,
                    &mut shaped.clusters,
                    &mut map,
                    &mut shaped.starts,
                );
                // 字距按字符累加到所属簇；簇宽以"整形 + 字距"为准。
                let cluster_count = shaped.clusters.len() - base as usize;
                spacing.clear();
                spacing.resize(cluster_count, 0.0);
                for (k, ch) in chars[i..j].iter().enumerate() {
                    let extra = style.text.letter_spacing
                        + if ch.c == ' ' {
                            style.text.word_spacing
                        } else {
                            0.0
                        };
                    spacing[(map[k] - base) as usize] += extra;
                }
                for (local, &extra) in spacing.iter().enumerate() {
                    let index = base as usize + local;
                    let cluster = shaped.clusters[index];
                    let advance = (cluster.advance + extra).max(0.0);
                    shaped.clusters[index].advance = advance;
                    let start = cluster.glyph_start as usize;
                    let end = start + cluster.glyph_len as usize;
                    crate::shape::pin_cluster(&mut shaped.glyphs[start..end], advance);
                }
            } else {
                // 缺字不猜：仍然占位（宽度取 measurer 的 advance），但不产字形。
                for ch in &chars[i..j] {
                    let advance = self
                        .env
                        .measurer
                        .advance(ch.c, font, style.font.size)
                        .max(0.0);
                    shaped.clusters.push(Cluster {
                        glyph_start: shaped.glyphs.len() as u32,
                        glyph_len: 0,
                        advance,
                        ch: pieces[ch.piece as usize].span.start + ch.off,
                        gap: 0.0,
                    });
                }
                map.extend((0..(j - i) as u32).map(|local| base + local));
            }

            for (k, ch) in chars[i..j].iter_mut().enumerate() {
                ch.cluster = map[k];
                ch.head = k == 0 || map[k] != map[k - 1];
            }
            i = j;
        }
    }

    /// 给一个簇减半宽：改簇宽，并把差值写回末字形，量到的和画出来的同步。
    fn trim_cluster(shaped: &mut Shaped, cluster: u32, delta: f32) {
        let slot = &mut shaped.clusters[cluster as usize];
        let delta = delta.min(slot.advance).max(0.0);
        if delta <= 0.0 {
            return;
        }
        slot.advance -= delta;
        let start = slot.glyph_start as usize;
        let end = start + slot.glyph_len as usize;
        crate::shape::pin_cluster(&mut shaped.glyphs[start..end], slot.advance);
    }

    /// 成对标点挤压：相邻两个全角标点之间收半宽，规则表在 `punct.rs`。
    ///
    /// 只压拥有空白半边的那一个（开标点压左、闭标点压右），所以一对最多少
    /// 半宽；这里不挪字形墨迹，`Glyph.dx` 只表达前进宽度。
    fn apply_trim(&self, chars: &[Ch], shaped: &mut Shaped, em: f32) {
        let table = &self.typo.punct;
        let half = em * 0.5;
        for pair in chars.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            if !left.head || !right.head || left.c == '\n' || right.c == '\n' {
                continue;
            }
            let Some(target) = crate::punct::trim_target(table, left.c, right.c) else {
                continue;
            };
            let trimmed = match target {
                crate::punct::Trim::Left => left,
                crate::punct::Trim::Right => right,
            };
            Self::trim_cluster(shaped, trimmed.cluster, half);
        }
    }

    /// 中西文自动间距：在表意文字与拉丁字母/数字之间加 1/4 em。
    ///
    /// 空隙挂在**左**字符的簇上，所以行首永远不会有空隙；行末的空隙在
    /// `emit_line` 里收回，保证"不插在行首行尾"。
    fn apply_autospacing(&self, chars: &[Ch], shaped: &mut Shaped, em: f32) {
        let gap = em * self.typo.punct.autospace;
        if gap <= 0.0 {
            return;
        }
        for pair in chars.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            if !left.head || !right.head || left.c == '\n' || right.c == '\n' {
                continue;
            }
            if !crate::punct::needs_autospacing(left.c, right.c) {
                continue;
            }
            let slot = &mut shaped.clusters[left.cluster as usize];
            slot.advance += gap;
            slot.gap += gap;
            let start = slot.glyph_start as usize;
            let end = start + slot.glyph_len as usize;
            crate::shape::pin_cluster(&mut shaped.glyphs[start..end], slot.advance);
        }
    }

    /// 找出可断字的词内断点，并给词内每个字符记一个"预留连字符宽度"。
    ///
    /// 预留让断行时不必回头重排：只要在词内断行，行末的 `-` 一定放得下。
    fn hyphen_points(
        &self,
        pieces: &[Piece],
        chars: &[Ch],
        hyphenator: &dyn crate::Hyphenator,
        points: &mut Vec<usize>,
        reserve: &mut [f32],
    ) {
        let mut word = String::new();
        let mut word_start = 0usize;
        let mut i = 0usize;
        let mut breaks: Vec<u16> = Vec::new();
        loop {
            let inside = i < chars.len() && chars[i].c.is_ascii_alphabetic();
            if inside {
                if word.is_empty() {
                    word_start = i;
                }
                word.push(chars[i].c);
                i += 1;
                continue;
            }
            if !word.is_empty() {
                if word.len() >= 5 {
                    hyphenator.breaks(&word, &mut breaks);
                    if !breaks.is_empty() {
                        let style = pieces[chars[word_start].piece as usize].style;
                        let font = self.font_for(&chars[word_start], pieces);
                        let dash = self
                            .env
                            .measurer
                            .advance('-', font, style.font.size)
                            .max(0.0);
                        if dash > 0.0 {
                            for slot in &mut reserve[word_start..i] {
                                *slot = dash;
                            }
                        }
                        for at in &breaks {
                            let index = word_start + *at as usize;
                            if index < i && chars[index].head {
                                points.push(index);
                            }
                        }
                    }
                }
                word.clear();
            }
            if i >= chars.len() {
                break;
            }
            i += 1;
        }
    }

    /// 在 `line_start..=want` 里找最靠后、且"文本 + 连字符"放得下的断字点。
    ///
    /// 连字符的宽度取词内预留值（`reserve`），它是按词首字符的样式量的。
    fn fit_hyphen(
        chars: &[Ch],
        shaped: &Shaped,
        points: &[usize],
        reserve: &[f32],
        line_start: usize,
        want: usize,
        w: f32,
    ) -> Option<usize> {
        // 候选包括“最靠后的可断点” `want` 本身，以及它前面的词内断字点。
        // 宽度按 [line_start, want) 建一次前缀和：原来每个候选都从
        // `line_start` 重新加一遍，最坏是 O(候选数 × 行长)。
        let mut prefix: Vec<f32> = Vec::with_capacity(want - line_start + 1);
        prefix.push(0.0);
        let mut acc = 0.0f32;
        for ch in &chars[line_start..want] {
            if ch.head {
                acc += shaped.clusters[ch.cluster as usize].advance;
            }
            prefix.push(acc);
        }

        let mut candidates: Vec<usize> = Vec::new();
        candidates.push(want);
        for &point in points.iter().rev() {
            if point < want && point > line_start {
                candidates.push(point);
            }
        }
        for at in candidates {
            let width = prefix[at - line_start];
            let dash = reserve.get(at.saturating_sub(1)).copied().unwrap_or(0.0);
            if width + dash <= w + 0.001 {
                return Some(at);
            }
        }
        None
    }

    fn break_lines(
        &mut self,
        pieces: &[Piece],
        x0: f32,
        y: &mut f32,
        w: f32,
        container: ComputedStyle,
    ) {
        let mut chars: Vec<Ch> = Vec::new();
        self.flatten(pieces, &mut chars);
        if chars.is_empty() {
            return;
        }
        // 首屏预算下先只处理前缀：整形与断行都是 O(段落长度)，一个几十万
        // 字符的单段落本身就要几十毫秒。上限按“每字符至少 2px”估，足够
        // 盖住任何一屏；真不够时调用方会发现覆盖高度不足并改用整章。
        if let Some(cap) = self.text_cap {
            if chars.len() > cap {
                chars.truncate(cap);
                self.flow.text_capped = true;
            }
        }
        self.resolve_bidi(&mut chars, container.dir);
        let mut shaped = Shaped::default();
        self.shape_chars(pieces, &mut chars, &mut shaped);
        // 一个簇必须同级：跨级簇在重排时会被拆散，取簇首的级并灌回整簇。
        let mut index = 0usize;
        while index < chars.len() {
            let head = chars[index].level;
            let cluster = chars[index].cluster;
            index += 1;
            while index < chars.len() && chars[index].cluster == cluster {
                chars[index].level = head;
                index += 1;
            }
        }

        let block = self.next_block;
        self.next_block += 1;
        let item_start = self.cur.items.len();
        let mut order: u16 = 0;

        // 块上没有显式对齐方式时用档案给的初始值（中文正文 = 两端对齐）。
        let mut base_style = container;
        if let Some(align) = self.typo.initial_align {
            if base_style.text.align == TextAlign::Start {
                base_style.text.align = align;
            }
        }
        let em = base_style.font.size;

        // 中文排版政策是段落级的：块上没有就取任意一个内联片段上打开的开关
        // （政策是文档级设置，宿主可能挂在 body 也可能挂在 span 上）。
        let mut rules = base_style.text.rules;
        for piece in pieces {
            let piece_rules = piece.style.text.rules;
            rules.spacing_trim |= piece_rules.spacing_trim;
            rules.hanging_punctuation |= piece_rules.hanging_punctuation;
            rules.autospacing |= piece_rules.autospacing;
        }
        if rules.spacing_trim {
            self.apply_trim(&chars, &mut shaped, em);
        }
        if rules.autospacing {
            self.apply_autospacing(&chars, &mut shaped, em);
        }

        // 断字：只有 hyphens:auto 且宿主注入了词典才找断点。断点落在字符边界、
        // 不拆簇；词典是入参，所以同一份输入必然得到同一组断点。
        let hyphens_on = (base_style.text.hyphens
            || pieces.iter().any(|piece| piece.style.text.hyphens))
            && self.env.measurer.hyphenator().is_some();
        let mut hyphen_points: Vec<usize> = Vec::new();
        // 没有断字词典时不需要这张表（中文就是这种情况）：省一次按段的
        // 归零，别让“没打开的功能”付内存带宽。
        let mut hyphen_reserve: Vec<f32> = if hyphens_on {
            alloc::vec![0.0; chars.len()]
        } else {
            Vec::new()
        };
        if hyphens_on {
            if let Some(hyphenator) = self.env.measurer.hyphenator() {
                self.hyphen_points(
                    pieces,
                    &chars,
                    hyphenator,
                    &mut hyphen_points,
                    &mut hyphen_reserve,
                );
            }
        }
        let hyphen_points = hyphen_points;
        let indent = base_style
            .text
            .indent
            .resolve(w, em)
            .unwrap_or(0.0)
            .clamp(0.0, w);

        let nowrap = matches!(
            base_style.text.white_space,
            WhiteSpace::Nowrap | WhiteSpace::Pre
        ) || pieces.iter().any(|p| {
            matches!(
                p.style.text.white_space,
                WhiteSpace::Nowrap | WhiteSpace::Pre
            )
        });
        // pre 系模式保留行首空格；Normal / Nowrap / PreLine 在软换行后跳过行首空白。
        let preserve_spaces = matches!(
            base_style.text.white_space,
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
        ) || pieces.iter().any(|p| {
            matches!(
                p.style.text.white_space,
                WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
            )
        });
        let mut line_start = 0usize;
        let mut last_break: Option<usize> = None;
        let mut used = indent;
        let mut i = 0usize;
        let mut first = true;
        // 上一条被产出的行（起始字符下标、是否段首行）：孤字处理要回头重排它。
        let mut prev_line: Option<(usize, bool)> = None;
        // 被拉回来重排的那一行，末尾强制均排。
        let mut pulled: Option<usize> = None;

        // 整段一起挑断点（Knuth–Plass）。`\n` 是硬换行，出现在段落里就退回
        // 贪心：那种段落是「几段硬拆开的文字」，每段自己才是断行单位。
        //
        // 只排到倒数第二行，末行仍走下面那套（孤字修复、均排、`break-after`）。
        if let Some((prev_start, prev_first, last)) = {
            let optimal = self.typo.line.plan == crate::typography::LinePlan::Optimal
                && !nowrap
                && !chars.iter().any(|ch| ch.c == '\n');
            if optimal {
                self.emit_optimal(
                    pieces,
                    &chars,
                    &mut shaped,
                    &hyphen_points,
                    &hyphen_reserve,
                    rules.hanging_punctuation,
                    x0,
                    y,
                    w,
                    indent,
                    base_style,
                    block,
                    &mut order,
                )
            } else {
                None
            }
        } {
            prev_line = Some((prev_start, prev_first));
            line_start = last;
            first = false;
            // 循环条件立刻为假：下面的贪心循环整段跳过，一行都不产。
            i = chars.len();
        }

        while i < chars.len() {
            // `emit_line` 用尽行数/首屏预算后会置位；在这里收手，
            // 后面的 `count` / `avoid_after` / 两端对齐仍对已产出的行收尾。
            if self.stopped() {
                break;
            }
            if chars[i].c == '\n' {
                // 这一段就是段落末行（换行是段落的终点，不是断行的结果），
                // 所以孤字要在产行**之前**修——否则等循环转到下一段，末行已经
                // 定稿了。全书的段落几乎都以换行结尾，漏了这里等于漏了全书。
                let mut start = line_start;
                if let Some((prev_start, prev_first)) = prev_line {
                    if let Some((at, pulled_index)) = self.fix_orphan(
                        pieces,
                        &chars,
                        &shaped,
                        x0,
                        y,
                        w,
                        indent,
                        nowrap,
                        base_style,
                        block,
                        &mut order,
                        (prev_start, prev_first),
                        (line_start, i),
                    ) {
                        if let Some(index) = pulled_index {
                            pulled = Some(index);
                        }
                        start = at;
                    }
                }
                let pad = if first { indent } else { 0.0 };
                self.emit_line(
                    pieces,
                    &chars[start..i],
                    &shaped,
                    x0,
                    y,
                    w,
                    pad,
                    false,
                    base_style,
                    block,
                    &mut order,
                );
                first = false;
                prev_line = None;
                line_start = i + 1;
                used = 0.0;
                last_break = None;
                i += 1;
                continue;
            }
            let adv = if chars[i].head {
                shaped.clusters[chars[i].cluster as usize].advance
            } else {
                0.0
            };
            // 行末悬挂：闭标点最多探出右边界半宽，只影响"放没放下"，
            // 字形坐标不动，所以这里只放宽 fit 判定。
            let mut fits = used + adv <= w + 0.001;
            // 行末标点挤压（CLREQ §6.3.2.3 / GB/T 15834—2011 5.1.10）：
            // 全角标点落行末时压到半宽。比悬挂优先：压在版心里比探出版心更像纸书。
            let mut squeeze = 0.0f32;
            if !fits && !nowrap && i > line_start && chars[i].head {
                if let Some(room) = crate::punct::line_end_fit(&self.typo.punct, chars[i].c, adv) {
                    if used + room <= w + 0.001 {
                        fits = true;
                        squeeze = adv - room;
                    }
                }
            }
            if !fits && rules.hanging_punctuation && i > line_start && chars[i].head {
                // 连续两个标点不悬挂：CLREQ §6.1.3 末句。挂一串会让行尾看起来
                // 像漏字，比不挂更糟。
                let consecutive = chars.get(i + 1).is_some_and(|next| {
                    crate::punct::class_of(&self.typo.punct, next.c)
                        != crate::punct::PunctClass::None
                });
                if !(consecutive && self.typo.punct.hang_single_only) {
                    if let Some(hang) = crate::punct::hang_amount(&self.typo.punct, chars[i].c, adv)
                    {
                        if used + adv - hang <= w + 0.001 {
                            fits = true;
                        }
                    }
                }
            }
            if squeeze > 0.0 {
                // 压完之后这个标点一定是本行最后一个字（再往后的字符更放不下），
                // 所以直接在这里断行，不让压缩过的字留在行中间。
                Self::trim_cluster(&mut shaped, chars[i].cluster, squeeze);
                let pad = if first { indent } else { 0.0 };
                prev_line = Some((line_start, first));
                self.emit_line(
                    pieces,
                    &chars[line_start..i + 1],
                    &shaped,
                    x0,
                    y,
                    w,
                    pad,
                    false,
                    base_style,
                    block,
                    &mut order,
                );
                first = false;
                line_start = i + 1;
                if !preserve_spaces {
                    while line_start < chars.len() && chars[line_start].c == ' ' {
                        line_start += 1;
                    }
                }
                i = line_start;
                used = 0.0;
                last_break = None;
                continue;
            }
            if !nowrap && !fits && i > line_start {
                let normal = last_break.filter(|&b| b > line_start && b <= i);
                let hyphen = hyphen_points
                    .iter()
                    .rev()
                    .copied()
                    .find(|&b| b > line_start && b <= i);
                let (brk, hyphenated) = match (normal, hyphen) {
                    (Some(n), Some(h)) if h > n => {
                        match Self::fit_hyphen(
                            &chars,
                            &shaped,
                            &hyphen_points,
                            &hyphen_reserve,
                            line_start,
                            h,
                            w,
                        ) {
                            Some(at) => (at, true),
                            None => (n, false),
                        }
                    }
                    (Some(n), _) => (n, false),
                    (None, Some(h)) => {
                        match Self::fit_hyphen(
                            &chars,
                            &shaped,
                            &hyphen_points,
                            &hyphen_reserve,
                            line_start,
                            h,
                            w,
                        ) {
                            Some(at) => (at, true),
                            None => (i, false),
                        }
                    }
                    (None, None) => (i, false),
                };
                let pad = if first { indent } else { 0.0 };
                prev_line = Some((line_start, first));
                self.emit_line(
                    pieces,
                    &chars[line_start..brk],
                    &shaped,
                    x0,
                    y,
                    w,
                    pad,
                    hyphenated,
                    base_style,
                    block,
                    &mut order,
                );
                first = false;
                line_start = brk;
                if !preserve_spaces {
                    while line_start < chars.len() && chars[line_start].c == ' ' {
                        line_start += 1;
                    }
                }
                i = line_start;
                used = 0.0;
                last_break = None;
                continue;
            }
            used += adv;
            if i + 1 < chars.len()
                && chars[i].cluster != chars[i + 1].cluster
                && crate::linebreak::can_break(
                    chars[i].c,
                    chars[i + 1].c,
                    pieces[chars[i].piece as usize].style.text.word_break,
                )
            {
                last_break = Some(i + 1);
            }
            i += 1;
        }

        // 孤字处理（CLREQ §7.1.2）：段落末行只剩一个字（或一个字加标点）。
        // 段落以换行结尾的情形在循环里就地处理（见 `fix_orphan`），这里管的是
        // 文件末尾没有换行的那一段。
        if let Some((prev_start, prev_first)) = prev_line {
            if let Some((at, pulled_index)) = self.fix_orphan(
                pieces,
                &chars,
                &shaped,
                x0,
                y,
                w,
                indent,
                nowrap,
                base_style,
                block,
                &mut order,
                (prev_start, prev_first),
                (line_start, chars.len()),
            ) {
                if let Some(index) = pulled_index {
                    pulled = Some(index);
                }
                line_start = at;
            }
        }

        if line_start < chars.len() {
            let pad = if first { indent } else { 0.0 };
            self.emit_line(
                pieces,
                &chars[line_start..],
                &shaped,
                x0,
                y,
                w,
                pad,
                false,
                base_style,
                block,
                &mut order,
            );
        }

        let count = self.cur.items[item_start..]
            .iter()
            .filter(|item| matches!(item, Item::Line(_)))
            .count()
            .min(u16::MAX as usize) as u16;
        if count == 0 {
            return;
        }
        for item in &mut self.cur.items[item_start..] {
            if let Item::Line(line) = item {
                line.len = count;
            }
        }
        if !self.stopped() {
            if let Some(Item::Line(line)) = self.cur.items[item_start..]
                .iter_mut()
                .rev()
                .find(|item| matches!(item, Item::Line(_)))
            {
                line.avoid_after = container.brk.after == Break::Avoid;
            }
        }
        if base_style.text.align == TextAlign::Justify {
            let lines: Vec<usize> = (item_start..self.cur.items.len())
                .filter(|&index| matches!(self.cur.items[index], Item::Line(_)))
                .collect();
            // 被 `max_lines` 截断时，最后一条只是“本块内最后一条”，
            // 原文后面还有内容；它仍然要按两端对齐撑开，否则同一前缀
            // 在截断/不截断两次排版里字节不一致。
            let last = if self.stopped() {
                None
            } else {
                lines.last().copied()
            };
            for index in lines {
                if Some(index) != last {
                    self.justify_line(index, x0, w, em);
                }
            }
        } else if let Some(index) = pulled {
            // 孤字拉回来之后，上一行必须均排（CLREQ §7.1.2）：少一个字却左对齐，
            // 行尾会多出一个很显眼的缺口。这个局部均排不受整篇对齐方式影响。
            if !self.stopped() {
                self.justify_line(index, x0, w, em);
            }
        }
    }

    /// 行末标点能少吃掉多少宽度：先挤压、后悬挂。（行级 DP 判定"放不放得下"用。）
    fn end_slack(&self, chars: &[Ch], shaped: &Shaped, b: usize, hanging: bool) -> (f32, f32) {
        let Some(last) = b.checked_sub(1).map(|at| &chars[at]) else {
            return (0.0, 0.0);
        };
        if !last.head {
            return (0.0, 0.0);
        }
        let advance = shaped.clusters[last.cluster as usize].advance;
        let squeeze = crate::punct::line_end_fit(&self.typo.punct, last.c, advance)
            .map(|room| advance - room)
            .unwrap_or(0.0);
        let hang = if hanging {
            crate::punct::hang_amount(&self.typo.punct, last.c, advance).unwrap_or(0.0)
        } else {
            0.0
        };
        (squeeze, hang)
    }

    /// 行级动态规划（Knuth–Plass）：一段的所有断点一起挑。
    ///
    /// 贪心只看眼前一行：放不下就断。可是一段文字好不好看是整体的——把某一行
    /// 收紧一点，后面几行就都不留大缺口；末行只剩一个字，往回退一行就能救。
    /// 代价函数把「这一行被拉开/收紧多少」「断字」「孤字」放在同一把尺子上，
    /// 让整段最差的那一行尽量好，而不是每行各管各的。
    ///
    /// 只排到**倒数第二行**：最后一行交回调用方，那里的孤字修复、均排和
    /// `break-after` 收尾都还是老路子。返回 `(上一行起点, 上一行是否段首,
    /// 末行起点)`，`None` 表示交给贪心。
    #[allow(clippy::too_many_arguments)]
    fn emit_optimal(
        &mut self,
        pieces: &[Piece],
        chars: &[Ch],
        shaped: &mut Shaped,
        hyphen_points: &[usize],
        hyphen_reserve: &[f32],
        hanging: bool,
        x0: f32,
        y: &mut f32,
        w: f32,
        indent: f32,
        base_style: ComputedStyle,
        block: u32,
        order: &mut u16,
    ) -> Option<(usize, bool, usize)> {
        let em = base_style.font.size;
        let n = chars.len();
        let preserve_spaces = matches!(
            base_style.text.white_space,
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
        ) || pieces.iter().any(|p| {
            matches!(
                p.style.text.white_space,
                WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
            )
        });

        // 前缀和：行宽 = `cum[b] - cum[a] + indent`（段首行加缩进）。
        let mut cum = alloc::vec![0.0f32; n + 1];
        let mut heads = alloc::vec![0u32; n + 1];
        let mut spaces = alloc::vec![0u32; n + 1];
        // 最宽的一个簇：行末挤压/悬挂最多只能收回它的半个身位，DP 用它判断
        // “再往后都不可能放下”。
        let mut max_advance = 0.0f32;
        for (at, ch) in chars.iter().enumerate() {
            let advance = if ch.head {
                shaped.clusters[ch.cluster as usize].advance
            } else {
                0.0
            };
            max_advance = max_advance.max(advance);
            cum[at + 1] = cum[at] + advance;
            heads[at + 1] = heads[at] + u32::from(ch.head && ch.c != ' ');
            spaces[at + 1] = spaces[at] + u32::from(ch.head && ch.c == ' ');
        }

        // 行断类每个字符只算一次：`lb_of` 是几千条区间的二分，而 DP 里的
        // 每个候选行首都要问一次“这里能不能断”。
        let lbs: Vec<crate::linebreak_table::Lb> = chars
            .iter()
            .map(|ch| crate::linebreak_table::lb_of(ch.c))
            .collect();

        // 候选行首：每个合法断点（软换行后跳过行首空白）。
        let mut starts: Vec<usize> = Vec::with_capacity(n + 2);
        starts.push(0);
        for b in 1..=n {
            if b < n
                && (chars[b - 1].cluster == chars[b].cluster
                    || !{
                        let word_break = pieces[chars[b].piece as usize].style.text.word_break;
                        match word_break {
                            ebook_ir::WordBreak::BreakAll => true,
                            ebook_ir::WordBreak::KeepAll => chars[b - 1].c == ' ',
                            _ => crate::linebreak::can_break_classes(
                                chars[b - 1].c,
                                chars[b].c,
                                lbs[b - 1],
                                lbs[b],
                            ),
                        }
                    })
            {
                continue;
            }
            let mut next = b;
            if !preserve_spaces {
                while next < n && chars[next].c == ' ' {
                    next += 1;
                }
            }
            if next > *starts.last().unwrap() {
                starts.push(next);
            }
        }

        // 行末挤压/悬挂只跟断点位置 `b` 有关，而内层循环会对同一个 `b`
        // 反复问：预算一次，DP 里只查数组。
        let mut slack: Vec<(f32, f32)> = alloc::vec![(0.0, 0.0); n + 1];
        for (b, slot) in slack.iter_mut().enumerate().skip(1) {
            *slot = self.end_slack(chars, shaped, b, hanging);
        }
        // 断字点也一样：`starts[j]` 是不是断字点与 `i` 无关。
        let hyphen_at: Vec<bool> = starts
            .iter()
            .map(|&b| b < n && hyphen_points.binary_search(&b).is_ok())
            .collect();

        // 最短路：`best[j]` = 排到 `starts[j]` 为止的最小代价。
        let m = starts.len();
        let cost = self.typo.line.cost;
        let mut best = alloc::vec![f32::INFINITY; m];
        let mut from = alloc::vec![usize::MAX; m];
        let mut broken = alloc::vec![false; m];
        best[0] = 0.0;
        for i in 0..m {
            if !best[i].is_finite() {
                continue;
            }
            let pad = if i == 0 { indent } else { 0.0 };
            for j in i + 1..m {
                let (a, b) = (starts[i], starts[j]);
                // 窗口：自然宽度超过版心一半左右就不可能收得下，后面的只会更宽。
                if cum[b] - cum[a] + pad > w * 1.5 + em {
                    break;
                }
                let gap = f32::from((heads[b] - heads[a]).saturating_sub(1) as u16);
                let space = f32::from((spaces[b] - spaces[a]) as u16);
                let (squeeze, hang) = slack[b];
                let mut width = cum[b] - cum[a] + pad;
                let hyphen = hyphen_at[j];
                let mut penalty = 0.0;
                if hyphen {
                    width += hyphen_reserve[b];
                    penalty = cost.hyphen;
                }
                let last = j == m - 1;
                if width > w + 0.001 {
                    // 挤压优先于悬挂：压进版心比探出版心像纸书。
                    if squeeze > 0.0 && width - squeeze <= w + 0.001 {
                        width -= squeeze;
                    } else if !last && hang > 0.0 && width - hang <= w + 0.001 {
                        // 段末行不悬挂：它是散行，探出半格比留一格难看。
                        width -= hang;
                    } else {
                        // 断点越往后越宽（断字预留除外），一旦超过“最多能靠
                        // 挤压/悬挂收回”的上限，后面的都不用试了。窗口里
                        // 剩下一半的候选就是这样省掉的。
                        if !hyphen
                            && width
                                > w + max_advance
                                    * self
                                        .typo
                                        .punct
                                        .hang_ratio
                                        .max(self.typo.punct.line_end_ratio)
                                    + 0.001
                        {
                            break;
                        }
                        continue;
                    }
                }
                let delta = w - width;
                let stretch_cap = (gap + space) * em * 0.5;
                let shrink_cap =
                    gap * em * self.typo.line.gap_shrink + space * em * self.typo.line.space_shrink;
                // 比例 = 这一行要把留下的空（或超出）摊到每处缝隙上的份额。
                // 收不下就不可行；拉不开（只有一个字，没有缝）也不可行——
                // 否则「一行只放一个字」会因为「没有缝可摊」而被算成零代价。
                let ratio = if delta < 0.0 {
                    if shrink_cap <= 0.0001 {
                        continue;
                    }
                    -delta / shrink_cap
                } else if last {
                    // 段末行允许短，不摊也不罚（孤字另算）。
                    0.0
                } else if stretch_cap <= 0.0001 {
                    continue;
                } else {
                    delta / stretch_cap
                };
                if ratio > 1.0 {
                    continue;
                }
                let badness = 100.0 * ratio * ratio * ratio;
                let mut total = (10.0 + badness) * (10.0 + badness) + penalty * penalty;
                if last
                    && self.typo.page.orphan_char
                    && is_single_char_orphan(&chars[a..b], &self.typo.punct)
                {
                    total += cost.orphan;
                }
                let candidate = best[i] + total;
                if candidate < best[j] {
                    best[j] = candidate;
                    from[j] = i;
                    broken[j] = hyphen;
                }
            }
        }
        if !best[m - 1].is_finite() {
            return None;
        }
        let mut plan: Vec<usize> = Vec::new();
        let mut at = m - 1;
        while at != 0 {
            if from[at] == usize::MAX {
                return None;
            }
            plan.push(at);
            at = from[at];
        }
        plan.reverse();
        if plan.len() < 2 {
            return None;
        }

        // 段末行如果靠挤压才放得下，就把那个标点先压了——调用方产末行时用的
        // 是同一份 `shaped`，压完它自然就放得下了。
        if let Some(a) = from[m - 1].checked_sub(0).map(|_| starts[from[m - 1]]) {
            let (squeeze, _) = self.end_slack(chars, shaped, n, hanging);
            if cum[n] - cum[a] + squeeze > w + 0.001 && squeeze > 0.0 {
                if let Some(last) = chars[n - 1].head.then_some(&chars[n - 1]) {
                    Self::trim_cluster(shaped, last.cluster, squeeze);
                }
            }
        }

        // 按计划产行；最后一行留给调用方。
        let mut a_at = 0usize;
        let mut prev = (0usize, true);
        for (k, &b_at) in plan.iter().enumerate() {
            let (a, b) = (starts[a_at], starts[b_at]);
            if k + 1 == plan.len() {
                return Some((prev.0, prev.1, a));
            }
            let pad = if a_at == 0 { indent } else { 0.0 };
            let hyphen = broken[b_at];
            let mut width = cum[b] - cum[a] + pad;
            if hyphen {
                width += hyphen_reserve[b];
            }
            if width > w + 0.001 {
                let (squeeze, _) = self.end_slack(chars, shaped, b, hanging);
                if squeeze > 0.0 && width - squeeze <= w + 0.001 {
                    Self::trim_cluster(shaped, chars[b - 1].cluster, squeeze);
                }
            }
            self.emit_line(
                pieces,
                &chars[a..b],
                shaped,
                x0,
                y,
                w,
                pad,
                hyphen,
                base_style,
                block,
                order,
            );
            // 计划里允许「收一点才放得下」的行（CLREQ §6.2.2.3 的压缩侧）：
            // 断行时算过容量，这里真把它收进去。收不动就留着（极少）。
            let index = self.cur.items.len() - 1;
            self.shrink_line(index, x0, w, em);
            prev = (a, a_at == 0);
            a_at = b_at;
        }
        None
    }

    /// 段落末行只剩一个字时的修复（CLREQ §7.1.2）。
    ///
    /// 两条路，先便宜后贵：
    ///
    /// 1. **往下挪**：从上一行取「一个字 + 紧跟的标点」下来。只挪一个字不够——
    ///    上一行末尾是标点时（中文里一半的段落都这样），挪下来的那个字是标点，
    ///    末行就以标点开头了。所以挪的是从某个合法断点开始的一整块。
    /// 2. **压行**：往回挪不动（上一行退一步末行就超宽）时，把整个末行收进
    ///    上一行——CLREQ §6.2.2.3 允许字缝收紧，收得下就收。
    ///
    /// 返回 `(新的末行起点, 该重新均排的行)`；`None` 表示救不了，什么都没改。
    #[allow(clippy::too_many_arguments)]
    fn fix_orphan(
        &mut self,
        pieces: &[Piece],
        chars: &[Ch],
        shaped: &Shaped,
        x0: f32,
        y: &mut f32,
        w: f32,
        indent: f32,
        nowrap: bool,
        base_style: ComputedStyle,
        block: u32,
        order: &mut u16,
        prev: (usize, bool),
        tail: (usize, usize),
    ) -> Option<(usize, Option<usize>)> {
        let (prev_start, prev_first) = prev;
        let (tail_start, tail_end) = tail;
        if !self.typo.page.orphan_char
            || nowrap
            || self.stopped()
            || tail_start < prev_start + 2
            || !is_single_char_orphan(&chars[tail_start..tail_end], &self.typo.punct)
        {
            return None;
        }
        let width = |from: usize| -> f32 {
            chars[from..tail_end]
                .iter()
                .filter(|ch| ch.head)
                .map(|ch| shaped.clusters[ch.cluster as usize].advance)
                .sum()
        };
        let last_bounds = match self.cur.items.last() {
            // 回滚到这一行字形的**起点**：它现在是字形数组的最后一段（行末连字符
            // 还会再往后一两个），所以 `end` 是数组末尾，截到那里等于什么都没删。
            Some(Item::Line(line)) => Some((line.glyphs.start, line.y, line.w)),
            _ => None,
        };
        let (glyph_start, back_y, prev_w) = last_bounds?;

        // 1. 往下挪：从最靠近末行的断点往回找，第一个「挪完末行不再孤」的。
        for at in (prev_start + 1..tail_start).rev() {
            if !chars[at].head
                || !crate::linebreak::can_break(
                    chars[at - 1].c,
                    chars[at].c,
                    pieces[chars[at].piece as usize].style.text.word_break,
                )
                || width(at) > w + 0.001
                || is_single_char_orphan(&chars[at..tail_end], &self.typo.punct)
            {
                continue;
            }
            // 回滚上一行（行、字形、计数、顺序号、y）再按新的断点重排。
            self.cur.items.pop();
            self.cur.glyphs.truncate(glyph_start as usize);
            self.cur.lines = self.cur.lines.saturating_sub(1);
            self.total_lines = self.total_lines.saturating_sub(1);
            *order = order.saturating_sub(1);
            *y = back_y;
            let pad = if prev_first { indent } else { 0.0 };
            self.emit_line(
                pieces,
                &chars[prev_start..at],
                shaped,
                x0,
                y,
                w,
                pad,
                false,
                base_style,
                block,
                order,
            );
            return Some((at, Some(self.cur.items.len() - 1)));
        }

        // 2. 压行：整个末行收进上一行。先算够不够，够才动。
        let merged = prev_w + width(tail_start);
        let need = merged - w;
        let heads = chars[prev_start..tail_end]
            .iter()
            .filter(|ch| ch.head)
            .count();
        let capacity =
            (heads.saturating_sub(1)) as f32 * self.typo.line.gap_shrink * base_style.font.size;
        if need <= 0.0 || need > capacity {
            return None;
        }
        self.cur.items.pop();
        self.cur.glyphs.truncate(glyph_start as usize);
        self.cur.lines = self.cur.lines.saturating_sub(1);
        self.total_lines = self.total_lines.saturating_sub(1);
        *order = order.saturating_sub(1);
        let pad = if prev_first { indent } else { 0.0 };
        self.emit_line(
            pieces,
            &chars[prev_start..tail_end],
            shaped,
            x0,
            y,
            w,
            pad,
            false,
            base_style,
            block,
            order,
        );
        // emit_line 会把 y 推到下一行，可这里行数没变（一行换一行），推回去。
        *y = back_y;
        let merged_index = self.cur.items.len() - 1;
        self.shrink_line(merged_index, x0, w, base_style.font.size);
        Some((tail_end, None))
    }

    /// 两端对齐：按 CLREQ §6.2.2.4 的档位分配余量。
    ///
    /// 第一档是西文词距，但每处最多拉半个字宽（再大就成了「天坑」）；
    /// 剩下的余量给字间隙均摊（均排）。只有西文、且词距已经封顶时，才把
    /// 余量全部压到最后一处词距上——宁可拉开，也不在行尾留缺口。
    fn justify_line(&mut self, index: usize, x0: f32, w: f32, em: f32) {
        let (line_x, line_w, slots) = match &self.cur.items[index] {
            Item::Line(line) => (line.x, line.w, line.stretch.clone()),
            _ => return,
        };
        let target = (w - (line_x - x0)).max(0.0);
        let extra = target - line_w;
        if extra <= 0.001 || slots.is_empty() {
            return;
        }
        let mut deltas: Vec<f32> = alloc::vec![0.0; slots.len()];
        let spaces = slots.iter().filter(|slot| slot.space).count();
        let gaps = slots.len() - spaces;
        if self.typo.line.justify == crate::typography::Justify::Flat || gaps == 0 {
            // 一档：把余量平摊在词距上（没有词距就摊字缝）。这是引入 profile
            // 之前的行为，`generic` 要逐字节保持它。
            let each = extra / if spaces > 0 { spaces } else { gaps } as f32;
            let mut seen = 0usize;
            for (delta, slot) in deltas.iter_mut().zip(&slots) {
                if spaces > 0 && !slot.space {
                    continue;
                }
                seen += 1;
                // 最后一格吃掉浮点余数，保证行宽精确等于版心。
                let last = seen == if spaces > 0 { spaces } else { gaps };
                *delta = if last {
                    extra - each * (seen - 1) as f32
                } else {
                    each
                };
            }
            self.shift_line(index, &deltas, target);
            return;
        }

        // 分档（CLREQ §6.2.2.4）：词距先吃，每处最多半个字宽；剩下的给字缝。
        let mut left = extra;
        let each = (left / spaces as f32).min(em * 0.5);
        for (delta, slot) in deltas.iter_mut().zip(&slots) {
            if slot.space {
                *delta = each;
                left -= each;
            }
        }
        if left > 0.0005 && gaps > 0 {
            let each = left / gaps as f32;
            let mut seen = 0usize;
            for (delta, slot) in deltas.iter_mut().zip(&slots) {
                if slot.space {
                    continue;
                }
                seen += 1;
                *delta = if seen == gaps {
                    left - each * (gaps - 1) as f32
                } else {
                    each
                };
            }
            left = 0.0;
        }
        if left > 0.0005 {
            if let Some(last) = slots.iter().rposition(|slot| slot.space) {
                deltas[last] += left;
            }
        }
        self.shift_line(index, &deltas, target);
    }

    /// 把每处伸缩量写到字形上：`deltas[i]` 对应 `line.stretch[i]`。
    ///
    /// 一个字形的位移会带动它后面所有字形（行是连续的），所以要累加。
    fn shift_line(&mut self, index: usize, deltas: &[f32], width: f32) {
        let (runs, slots) = match &self.cur.items[index] {
            Item::Line(line) => (line.runs.clone(), line.stretch.clone()),
            _ => return,
        };
        let mut origins = Vec::with_capacity(runs.len());
        let mut shift = 0.0f32;
        let mut next = 0usize;
        for run in &runs {
            origins.push(run.origin.x + shift);
            for glyph in run.glyphs.as_range() {
                if next < slots.len() && slots[next].glyph == glyph as u32 {
                    let delta = deltas[next];
                    self.cur.glyphs[glyph].dx += delta;
                    shift += delta;
                    next += 1;
                }
            }
        }
        if let Item::Line(line) = &mut self.cur.items[index] {
            for (run, origin) in line.runs.iter_mut().zip(origins) {
                run.origin.x = origin;
            }
            line.w = width;
        }
    }

    /// 压行：把这一行收紧到版心宽（CLREQ §6.2.2.3 的压缩侧）。
    ///
    /// 收得下返回 `true`，收不下返回 `false` 且**什么都不改**——调用方据此决定
    /// 要不要走这条方案。容量按档案给的字缝/词距上限算，所以能收多少是数据
    /// 说了算，不是这里拍的。
    fn shrink_line(&mut self, index: usize, x0: f32, w: f32, em: f32) -> bool {
        let (line_x, line_w, slots) = match &self.cur.items[index] {
            Item::Line(line) => (line.x, line.w, line.stretch.clone()),
            _ => return false,
        };
        let target = (w - (line_x - x0)).max(0.0);
        let over = line_w - target;
        if over <= 0.001 {
            return true;
        }
        if slots.is_empty() {
            return false;
        }
        let rules = self.typo.line;
        let cap: Vec<f32> = slots
            .iter()
            .map(|slot| {
                let per = if slot.space {
                    rules.space_shrink
                } else {
                    rules.gap_shrink
                };
                per * em
            })
            .collect();
        let total: f32 = cap.iter().sum();
        if total + 0.0001 < over {
            return false;
        }
        // 每格按自己的容量等比例收：容量大的多收，收完之后各行看起来一样紧。
        let k = over / total;
        let deltas: Vec<f32> = cap.iter().map(|cap| -cap * k).collect();
        self.shift_line(index, &deltas, target);
        true
    }

    fn metrics(&self, style: &ComputedStyle) -> (f32, f32, f32, f32) {
        let size = style.font.size;
        let font = self.env.measurer.select(&style.font);
        let ascent = self.env.measurer.ascent(font, size);
        let descent = self.env.measurer.descent(font, size);
        let line_height = resolve::line_px(style.line_height, size);
        let half = (line_height - ascent - descent) * 0.5;
        (ascent, descent, ascent + half, descent + half)
    }

    fn relative_shift(
        &self,
        style: &ComputedStyle,
        parent: &ComputedStyle,
        align: VerticalAlign,
    ) -> f32 {
        match align {
            VerticalAlign::Baseline | VerticalAlign::Top | VerticalAlign::Bottom => 0.0,
            VerticalAlign::Len(len) => {
                let line_height = resolve::line_px(style.line_height, style.font.size);
                -len.resolve(line_height, style.font.size).unwrap_or(0.0)
            }
            VerticalAlign::Super => -parent.font.size / 3.0,
            VerticalAlign::Sub => parent.font.size / 5.0,
            VerticalAlign::Middle => {
                let (ascent, descent, _, _) = self.metrics(style);
                self.env
                    .measurer
                    .x_height(parent.font.font, parent.font.size)
                    * 0.5
                    + (ascent - descent) * 0.5
            }
            VerticalAlign::TextTop => {
                let (ascent, _, _, _) = self.metrics(style);
                let (parent_ascent, _, _, _) = self.metrics(parent);
                ascent - parent_ascent
            }
            VerticalAlign::TextBottom => {
                let (_, descent, _, _) = self.metrics(style);
                let (_, parent_descent, _, _) = self.metrics(parent);
                parent_descent - descent
            }
        }
    }

    fn owner_id(&self, id: NodeId) -> Option<NodeId> {
        let mut current = Some(id);
        while let Some(node_id) = current {
            let node = self.doc.node(node_id);
            if !node.kind.is_text() && node.style.display == Display::Inline {
                return Some(node_id);
            }
            current = node.parent;
        }
        None
    }

    fn owner_chain(&self, owner: NodeId) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut current = Some(owner);
        while let Some(id) = current {
            let node = self.doc.node(id);
            chain.push(id);
            current = node.parent.filter(|&parent| {
                let node = self.doc.node(parent);
                !node.kind.is_text() && node.style.display == Display::Inline
            });
        }
        chain.reverse();
        chain
    }

    /// 该行的链接目标：按字符顺序找到第一个带 `link` 的内联祖先。
    ///
    /// 取最先出现字符的链上最内层链接（`<a>` 嵌套时内层赢），结果只依赖
    /// 行内容本身，所以同一份输入必然得到同样的 op。本轮**不合并**相邻行：
    /// 一行一个 `Op::Link`，便于逐行命中。
    fn line_link(&self, pieces: &[Piece], line: &[Ch]) -> Option<String> {
        if !self.has_links {
            return None;
        }
        // 同一个内联 owner 之后的所有字符都走同一条祖先链，只查一次。
        let mut seen: Vec<NodeId> = Vec::new();
        for ch in line {
            let node = pieces[ch.piece as usize].node;
            let Some(owner) = self.owner_id(node) else {
                continue;
            };
            if seen.contains(&owner) {
                continue;
            }
            seen.push(owner);
            for id in self.owner_chain(owner).into_iter().rev() {
                if let Some(link) = self.doc.node(id).link.as_ref() {
                    return Some(link.clone());
                }
            }
        }
        None
    }

    fn line_entries(
        &self,
        pieces: &[Piece],
        line: &[Ch],
        base_style: ComputedStyle,
    ) -> Vec<LineBoxEntry> {
        let (_, _, top_dist, bottom_dist) = self.metrics(&base_style);
        let mut entries = Vec::new();
        entries.push(LineBoxEntry {
            owner: None,
            align: VerticalAlign::Baseline,
            shift: 0.0,
            top_dist,
            bottom_dist,
        });

        // 先按首字母顺序收集最内层 owner（每个字符都调 `owner_chain` 会分配
        // 一个 Vec），再把它们的祖先链合并成去重列表。
        let mut innermost: Vec<NodeId> = Vec::new();
        for ch in line {
            if let Some(owner) = self.owner_id(pieces[ch.piece as usize].node) {
                if !innermost.contains(&owner) {
                    innermost.push(owner);
                }
            }
        }
        let mut owners: Vec<NodeId> = Vec::new();
        for owner in innermost {
            for id in self.owner_chain(owner) {
                if !owners.contains(&id) {
                    owners.push(id);
                }
            }
        }

        for owner in owners {
            let mut parent_style = base_style;
            let mut parent_shift = 0.0;
            let mut entry = None;
            for id in self.owner_chain(owner) {
                let style = self.doc.node(id).style;
                let align = style.text.vertical_align;
                let (_, _, top_dist, bottom_dist) = self.metrics(&style);
                let shift = parent_shift + self.relative_shift(&style, &parent_style, align);
                let current = LineBoxEntry {
                    owner: Some(id),
                    align,
                    shift,
                    top_dist,
                    bottom_dist,
                };
                parent_style = style;
                parent_shift = shift;
                entry = Some(current);
            }
            if let Some(entry) = entry {
                if entry.owner == Some(owner) {
                    entries.push(entry);
                }
            }
        }

        entries
    }

    /// 按 UAX #9 的级给整段文本定方向（L1 的行尾空白复位由库负责）。
    ///
    /// 段落方向来自 `Dir`，逐字符的级存进 `Ch.level`，后面的整形分组和
    /// 行内重排都只看这一个值，不再回头看样式。
    fn resolve_bidi(&self, chars: &mut [Ch], base: Dir) {
        if chars.is_empty() {
            return;
        }
        // 整段只有“左到右 / 空白 / 中性 / 逗号类分隔符”时，UAX #9 的结果就是
        // 每个字符 0 级（N1/N2 把这些中性字符并到相邻的 L 上）。中文正文几乎
        // 全落在这一类：省掉一次整段的 `BidiInfo` 构建。
        if base != Dir::Rtl && chars.iter().all(|ch| is_ltr_only(ch.c)) {
            for ch in chars.iter_mut() {
                ch.level = 0;
            }
            return;
        }
        let mut text = String::with_capacity(chars.len());
        let mut starts: Vec<usize> = Vec::with_capacity(chars.len());
        for ch in chars.iter() {
            starts.push(text.len());
            text.push(ch.c);
        }
        let level = if base == Dir::Rtl {
            unicode_bidi::Level::rtl()
        } else {
            unicode_bidi::Level::ltr()
        };
        let info = unicode_bidi::BidiInfo::new(&text, Some(level));
        for (index, ch) in chars.iter_mut().enumerate() {
            ch.level = info
                .levels
                .get(starts[index])
                .map(|level| level.number())
                .unwrap_or(level.number());
        }
    }

    /// 行的绘制顺序：逻辑下标按 UAX #9 L2 重排成视觉顺序。
    ///
    /// 重排以**簇**为单位，所以合字/组合字符不会被拆开；展开时簇内仍按逻辑
    /// 顺序，`Glyph.dx` 依次累加就是行内视觉位置。
    fn visual_order(&self, line: &[Ch]) -> Vec<usize> {
        let mut heads: Vec<(usize, unicode_bidi::Level)> = Vec::new();
        for (index, ch) in line.iter().enumerate() {
            if ch.head {
                let level = unicode_bidi::Level::new(ch.level)
                    .unwrap_or_else(|_| unicode_bidi::Level::ltr());
                heads.push((index, level));
            }
        }
        if heads.len() <= 1 {
            return (0..line.len()).collect();
        }
        let levels: Vec<unicode_bidi::Level> = heads.iter().map(|(_, level)| *level).collect();
        let order = unicode_bidi::BidiInfo::reorder_visual(&levels);
        let mut out = Vec::with_capacity(line.len());
        for &unit in &order {
            let head = heads[unit].0;
            let cluster = line[head].cluster;
            let mut index = head;
            while index < line.len() && line[index].cluster == cluster {
                out.push(index);
                index += 1;
            }
        }
        out
    }

    /// 注音排版：基文正常排，rt 用 0.5em 画在基线上方。
    ///
    /// rt 不参与断行宽度（`line_w` 里只有基文），字形宽度按基文簇宽平均分配，
    /// 所以注音始终对在基文上方；`Glyph.dy` 是相对基线的 -0.5em。
    fn ruby_run(
        &mut self,
        piece: &Piece,
        line: &[Ch],
        shaped: &Shaped,
        rt: Span,
        logical: &[usize],
        src_start: u32,
        baseline: f32,
        run_x: f32,
    ) -> Option<LaidRun> {
        let rt_text = self.doc.text_of(rt);
        if rt_text.is_empty() || logical.is_empty() {
            return None;
        }
        let size = piece.style.font.size * 0.5;
        if !(size > 0.0) {
            return None;
        }
        let rt_chars: Vec<char> = rt_text.chars().collect();
        let mut heads: Vec<(u32, f32)> = Vec::new();
        for &at in logical {
            if !line[at].head {
                continue;
            }
            let cluster = shaped.clusters[line[at].cluster as usize];
            heads.push((cluster.ch, cluster.advance));
        }
        if heads.is_empty() {
            return None;
        }
        let glyph_start = self.cur.glyphs.len() as u32;
        let mut count = 0u32;
        for (index, (ch, advance)) in heads.iter().enumerate() {
            let lo = index * rt_chars.len() / heads.len();
            let hi = (index + 1) * rt_chars.len() / heads.len();
            if hi <= lo {
                continue;
            }
            let each = advance / (hi - lo) as f32;
            for &c in &rt_chars[lo..hi] {
                let font = self.env.font_for(&piece.style.font, c);
                if !self.env.measurer.covers(c, font) {
                    continue;
                }
                self.cur.glyphs.push(Glyph {
                    gid: self.env.measurer.glyph_id(c, font),
                    dx: each,
                    dy: -size,
                    ch: ch.saturating_sub(src_start),
                });
                count += 1;
            }
        }
        if count == 0 {
            return None;
        }
        Some(LaidRun {
            font: self.env.measurer.select(&piece.style.font),
            size,
            color: piece.style.color,
            dir: Dir::Ltr,
            rotate: Rotate::None,
            origin: PointF::new(run_x, baseline),
            glyphs: Span::new(glyph_start, count),
            text: rt_text.into(),
            weight: piece.style.font.weight,
            style: piece.style.font.style,
            underline: piece.style.text.underline,
        })
    }

    fn emit_line(
        &mut self,
        pieces: &[Piece],
        line: &[Ch],
        shaped: &Shaped,
        x0: f32,
        y: &mut f32,
        w: f32,
        indent: f32,
        hyphen: bool,
        base_style: ComputedStyle,
        block: u32,
        order: &mut u16,
    ) {
        if line.is_empty() {
            return;
        }
        // 行数预算：在断行阶段就停，而不是排完整章再在组装侧截断。
        if self.total_lines >= self.line_limit {
            self.flow.truncated = true;
            return;
        }
        self.total_lines += 1;
        self.cur.lines += 1;
        let index = *order;
        *order = index.saturating_add(1);
        let brk = base_style.brk;

        let mut line_w = 0.0f32;
        for ch in line {
            if ch.head {
                line_w += shaped.clusters[ch.cluster as usize].advance;
            }
        }
        // 自动间距不插在行尾：最后一个簇的空隙在行宽里收回。
        let end_cluster = line.iter().rev().find(|ch| ch.head).map(|ch| ch.cluster);
        let gap_cut = end_cluster
            .map(|cluster| shaped.clusters[cluster as usize].gap)
            .unwrap_or(0.0);
        line_w -= gap_cut;

        // 行末连字符：独立一个 run，跟在最后一个字形后面。
        let last_char = line[line.len() - 1];
        let hyphen_style = pieces[last_char.piece as usize].style;
        let hyphen_font = self.font_for(&last_char, pieces);
        let hyphen_advance = if hyphen {
            self.env
                .measurer
                .advance('-', hyphen_font, hyphen_style.font.size)
                .max(0.0)
        } else {
            0.0
        };
        line_w += hyphen_advance;

        let mut entries = self.line_entries(pieces, line, base_style);
        let mut base_top = f32::INFINITY;
        let mut base_bottom = f32::NEG_INFINITY;
        let mut tallest = 0.0f32;
        for entry in &entries {
            if matches!(entry.align, VerticalAlign::Top | VerticalAlign::Bottom) {
                tallest = tallest.max(entry.top_dist + entry.bottom_dist);
            } else {
                base_top = base_top.min(entry.shift - entry.top_dist);
                base_bottom = base_bottom.max(entry.shift + entry.bottom_dist);
            }
        }
        // 行内图片按基线摆放：底边贴基线，太高的会把行盒往上顶。
        let mut image_top = 0.0f32;
        for ch in line {
            if ch.image.is_some() {
                if let PieceKind::Image { size, .. } = pieces[ch.piece as usize].kind {
                    let height = size.map(|s| s.h).unwrap_or(base_style.font.size * 1.5);
                    image_top = image_top.min(-height);
                }
            }
        }
        base_top = base_top.min(image_top);
        let line_h = (base_bottom - base_top).max(tallest).max(1.0);
        let line_top = base_top;
        let line_bottom = line_top + line_h;
        for entry in &mut entries {
            entry.shift = match entry.align {
                VerticalAlign::Top => line_top + entry.top_dist,
                VerticalAlign::Bottom => line_bottom - entry.bottom_dist,
                _ => entry.shift,
            };
        }

        // `start` / `end` 是逻辑值：RTL 段落的 start 在右边，end 在左边。
        // 不能直接映射成左/右，否则阿拉伯语/希伯来语正文的段落对齐是反的。
        // `text-indent` 从行首一侧扣：LTR 扣左、RTL 扣右；断行侧已经按
        // `w - indent` 算过可用宽度，这里只决定行盒画在哪。
        let rtl = base_style.dir == Dir::Rtl;
        let available = (w - indent).max(0.0);
        let row_x = if rtl { x0 } else { x0 + indent };
        let align_pad = match base_style.text.align {
            TextAlign::Center => (available - line_w) * 0.5,
            TextAlign::Start if rtl => available - line_w,
            TextAlign::End if !rtl => available - line_w,
            TextAlign::Start | TextAlign::End => 0.0,
            TextAlign::Justify => 0.0,
        }
        .max(0.0);

        let start_x = row_x + align_pad;
        let top = *y;
        let baseline = top - line_top;
        let mut cx = start_x;
        let mut runs: Vec<LaidRun> = Vec::new();
        let mut inline_ops: Vec<Op> = Vec::new();
        let mut missing: Vec<(NodeId, RectF)> = Vec::new();
        // 每个簇的末字形下标 + 是否空格簇，两端对齐按它在字形之间分余量。
        let mut ends: Vec<(u32, bool)> = Vec::new();

        let first = line[0];
        let last = line[line.len() - 1];
        let first_piece = &pieces[first.piece as usize];
        let last_piece = &pieces[last.piece as usize];
        let src_start = first_piece.span.start + first.off;
        // 行尾字节长度取**原文**字符，不能取 `text-transform` 之后的字符：
        // `ß` 转大写会变成两个 `S`，`last.c.len_utf8()` 是 1，而原文占 2 字节，
        // 直接用它会让 `LineBox.src` 少算最后一个字符的尾巴。
        let src_end = if last.image.is_some() {
            // 行内图片的占位字符不在原文里；保留旧行为，选区侧会跳过这类行。
            last_piece.span.start + last.off + last.c.len_utf8() as u32
        } else {
            let tail = self
                .doc
                .text_of(last_piece.span)
                .get(last.off as usize..)
                .unwrap_or("");
            let len = tail
                .chars()
                .next()
                .map_or(last.c.len_utf8(), char::len_utf8);
            last_piece.span.start + last.off + len as u32
        };
        let glyph_start_all = self.cur.glyphs.len() as u32;

        let visual = self.visual_order(line);
        let mut k = 0usize;
        while k < visual.len() {
            let at = visual[k];
            let piece_id = line[at].piece;
            let piece = &pieces[piece_id as usize];
            let style = piece.style;
            let shift = self
                .owner_id(piece.node)
                .and_then(|owner| {
                    entries
                        .iter()
                        .find(|entry| entry.owner == Some(owner))
                        .map(|entry| entry.shift)
                })
                .unwrap_or(0.0);
            let run_baseline = baseline + shift;
            if let Some(id) = line[at].image {
                // 行内图片：底边贴基线，宽度就是断行时算进去的那个宽度。
                let cluster = shaped.clusters[line[at].cluster as usize];
                let size = match piece.kind {
                    PieceKind::Image { size, .. } => size,
                    _ => None,
                };
                let height = size.map(|s| s.h).unwrap_or(base_style.font.size * 1.5);
                let rect = RectF::new(cx, run_baseline - height, cluster.advance, height);
                match size {
                    Some(_) => inline_ops.push(Op::Image {
                        id,
                        rect,
                        fit: Fit::Contain,
                    }),
                    None => {
                        // 尺寸依赖内容：发占位并记诊断，行高保持可预测。
                        inline_ops.push(Op::Unresolved(Unresolved {
                            node: piece.node,
                            rect,
                            reason: UnresolvedReason::SizeFromContent,
                        }));
                        self.cur.dirty.push(DirtyBlock {
                            node: piece.node,
                            rect,
                            reason: UnresolvedReason::SizeFromContent,
                        });
                    }
                }
                cx += cluster.advance;
                k += 1;
                continue;
            }
            let font = self.font_for(&line[at], pieces);
            let covered = self.env.measurer.covers(line[at].c, font);
            let rtl = line[at].level % 2 == 1;
            let glyph_start = self.cur.glyphs.len() as u32;
            let run_x = cx;
            let mut logical: Vec<usize> = Vec::new();
            while k < visual.len() {
                let current = visual[k];
                if line[current].piece != piece_id {
                    break;
                }
                let next_font = self.font_for(&line[current], pieces);
                let next_covered = self.env.measurer.covers(line[current].c, next_font);
                if next_font != font
                    || next_covered != covered
                    || (line[current].level % 2 == 1) != rtl
                {
                    break;
                }
                if line[current].head {
                    let cluster = shaped.clusters[line[current].cluster as usize];
                    let cut = if Some(line[current].cluster) == end_cluster {
                        gap_cut
                    } else {
                        0.0
                    };
                    if covered {
                        let start = cluster.glyph_start as usize;
                        let end = start + cluster.glyph_len as usize;
                        for glyph in &shaped.glyphs[start..end] {
                            self.cur.glyphs.push(Glyph {
                                gid: glyph.gid,
                                dx: glyph.dx,
                                dy: glyph.dy,
                                ch: cluster.ch.saturating_sub(src_start),
                            });
                        }
                        if cluster.glyph_len > 0 {
                            ends.push((self.cur.glyphs.len() as u32 - 1, line[current].c == ' '));
                            if cut != 0.0 {
                                if let Some(last) = self.cur.glyphs.last_mut() {
                                    last.dx -= cut;
                                }
                            }
                        }
                    }
                    cx += cluster.advance - cut;
                }
                logical.push(current);
                k += 1;
            }
            logical.sort_unstable();
            let mut text = String::new();
            for &current in &logical {
                text.push(line[current].c);
            }
            if covered {
                runs.push(LaidRun {
                    font,
                    size: style.font.size,
                    color: style.color,
                    dir: if rtl { Dir::Rtl } else { Dir::Ltr },
                    rotate: Rotate::None,
                    origin: PointF::new(run_x, run_baseline),
                    glyphs: Span::new(glyph_start, self.cur.glyphs.len() as u32 - glyph_start),
                    text,
                    weight: style.font.weight,
                    style: style.font.style,
                    underline: style.text.underline,
                });
                if let PieceKind::Ruby { rt } = piece.kind {
                    if let Some(run) = self.ruby_run(
                        piece,
                        line,
                        shaped,
                        rt,
                        &logical,
                        src_start,
                        run_baseline,
                        run_x,
                    ) {
                        runs.push(run);
                    }
                }
            } else {
                missing.push((
                    piece.node,
                    RectF::new(run_x, top, (cx - run_x).max(0.0), line_h),
                ));
            }
        }

        if hyphen {
            let piece = &pieces[last_char.piece as usize];
            let shift = self
                .owner_id(piece.node)
                .and_then(|owner| {
                    entries
                        .iter()
                        .find(|entry| entry.owner == Some(owner))
                        .map(|entry| entry.shift)
                })
                .unwrap_or(0.0);
            let run_x = cx;
            let covered = self.env.measurer.covers('-', hyphen_font);
            if covered {
                let glyph_start = self.cur.glyphs.len() as u32;
                // 连字符不属于原文：`ch` 停在行末最后一个字符上，选区不会越界。
                let ch = (src_end - src_start).saturating_sub(1);
                self.cur.glyphs.push(Glyph {
                    gid: self.env.measurer.glyph_id('-', hyphen_font),
                    dx: hyphen_advance,
                    dy: 0.0,
                    ch,
                });
                runs.push(LaidRun {
                    font: hyphen_font,
                    size: hyphen_style.font.size,
                    color: hyphen_style.color,
                    dir: Dir::Ltr,
                    rotate: Rotate::None,
                    origin: PointF::new(run_x, baseline + shift),
                    glyphs: Span::new(glyph_start, 1),
                    text: String::from("-"),
                    weight: hyphen_style.font.weight,
                    style: hyphen_style.font.style,
                    underline: hyphen_style.text.underline,
                });
            } else {
                missing.push((piece.node, RectF::new(run_x, top, hyphen_advance, line_h)));
            }
            cx += hyphen_advance;
        }

        // 行锚点的字节偏移是原文的**绝对**偏移（和 `LineBox.src` 同一套），
        // 不是节点内的偏移：`StyledDoc.text` 是整章的，`Locator.offset` 也是
        // 绝对偏移（`locator_at` / 搜索结果都用它）。用 `first.off` 会让
        // `location_of` 把命中定位到段落的最后一行。
        let anchor = self
            .doc
            .node(first_piece.node)
            .src
            .as_ref()
            .map(|a| a.with_offset(src_start));
        let glyphs = Span::new(
            glyph_start_all,
            self.cur.glyphs.len() as u32 - glyph_start_all,
        );
        let link = self.line_link(pieces, line);

        let mut unresolved: Vec<Op> = inline_ops;
        for (node, rect) in missing {
            unresolved.push(Op::Unresolved(Unresolved {
                node,
                rect,
                reason: UnresolvedReason::FontMissing,
            }));
            self.cur.dirty.push(DirtyBlock {
                node,
                rect,
                reason: UnresolvedReason::FontMissing,
            });
        }

        // 可伸缩的位置：全部词距 + 全部字缝（末字形之后没有缝，不算）。
        //
        // 一张表服务两件事：均排按 [`Justify`] 往里摊余量，压行按档案给的
        // 收紧上限往回缩。分成两张表就等于把同一份几何记两遍。
        let last = ends.last().map(|(glyph, _)| *glyph);
        let stretch: Vec<StretchSlot> = ends
            .iter()
            .filter(|(glyph, space)| *space || Some(*glyph) != last)
            .map(|(glyph, space)| StretchSlot {
                glyph: *glyph,
                space: *space,
            })
            .collect();

        self.cur.items.push(Item::Line(LaidLine {
            y: top,
            x: start_x,
            w: cx - start_x,
            h: line_h,
            baseline,
            dir: base_style.dir,
            src: Span::new(src_start, src_end.saturating_sub(src_start)),
            anchor,
            glyphs,
            node: first_piece.node,
            link,
            runs,
            unresolved,
            stretch,
            block,
            order: index,
            len: 0,
            orphans: brk.orphans,
            widows: brk.widows,
            force: index == 0 && brk.before == Break::Always,
            avoid_before: index == 0 && brk.before == Break::Avoid,
            avoid_after: false,
        }));
        *y = top + line_h;
        // 首屏预算：这一行已经把 `budget` 盖住了，后面的内容等宿主真的要
        // 滚动时再排。和行数预算共用“停止产行”的路径，但不算超限。
        if self.budget.is_some_and(|budget| *y >= budget) {
            self.flow.partial = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    /// 完整 UAX #9 的级，用来给快路做判据。
    fn slow_levels(text: &str) -> alloc::vec::Vec<u8> {
        let info = unicode_bidi::BidiInfo::new(text, Some(unicode_bidi::Level::ltr()));
        text.char_indices()
            .map(|(at, _)| info.levels.get(at).map(|level| level.number()).unwrap_or(0))
            .collect()
    }

    /// 快路的判据必须保证：接受的那些字符，跑完整算法也是每个字符 0 级。
    ///
    /// 判据按 UAX #9 的类来放行（L / 空白 / ON / CS），所以这里用各类的代表
    /// 字符两两、三三组合把边界打一遍：只要判据放行，级就必须全 0。
    #[test]
    fn ltr_fast_path_matches_uax9() {
        let reps = [
            '字', 'a', ' ', '\u{3000}', '。', '！', '（', '«', '，', ',', '.', ':', '\n', '\t',
        ];
        for &a in &reps {
            for &b in &reps {
                let text = format!("{a}{b}");
                assert!(text.chars().all(is_ltr_only), "{text:?} 应当走快路");
                assert!(
                    slow_levels(&text).iter().all(|&level| level == 0),
                    "{text:?} 的级不是全 0"
                );
                for &c in &reps {
                    let text = format!("{a}{b}{c}");
                    assert!(
                        slow_levels(&text).iter().all(|&level| level == 0),
                        "{text:?} 的级不是全 0"
                    );
                }
            }
        }
    }

    /// 数字、RTL、显式控制符会改变级，必须交给完整算法。
    #[test]
    fn digits_rtl_and_controls_take_the_slow_path() {
        for ch in ['1', '\u{0661}', 'א', '\u{202B}', '\u{200F}', '\u{2066}'] {
            assert!(!is_ltr_only(ch), "{ch:?} 不该走快路");
        }
    }
}
