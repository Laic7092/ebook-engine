//! 块级 `Flow` → wire 的投影。
//!
//! 引擎内部以块为单位（见 `flow::BlockLayout`），块内的字形下标是**局部**的；
//! 这里按块顺序把字形拼成一条全局数组，并把所有 `Span` 平移一个基址。
//! 只有这一处知道「块内下标」和「IR 下标」的换算，渲染、ABI、golden 都只
//! 看见投影后的结果。

use alloc::vec::Vec;
use ebook_ir::{BlockBox, DirtyBlock, Glyph, Op, Span};

use crate::flow::{Flow, Item, LaidLine};

/// 一块一块摊平后的 wire 输入。字段与旧 `Flow` 的平铺形态一致，
/// 组装侧（`lib.rs`）只认它。
#[derive(Default)]
pub(crate) struct Flat {
    pub(crate) items: Vec<Item>,
    pub(crate) glyphs: Vec<Glyph>,
    pub(crate) decorations: Vec<Op>,
    pub(crate) blocks: Vec<BlockBox>,
    pub(crate) dirty: Vec<DirtyBlock>,
}

/// 按块顺序摊平，并给每块的局部字形区间加上全局基址。
pub(crate) fn flatten(flow: Flow) -> Flat {
    let mut flat = Flat::default();
    for block in flow.blocks {
        let base = flat.glyphs.len() as u32;
        // 块内坐标是相对 `rect.y` 的；投影时再放回流坐标。
        let dy = block.rect.y;
        for mut item in block.items {
            shift_item(&mut item, dy);
            remap_item(&mut item, base);
            flat.items.push(item);
        }
        for mut op in block.decorations {
            crate::flow::shift_op(&mut op, dy);
            remap_op(&mut op, base);
            flat.decorations.push(op);
        }
        flat.glyphs.extend(block.glyphs);
        flat.blocks.push(BlockBox {
            node: block.node,
            rect: block.rect,
            anchor: block.anchor,
            lines: block.lines,
            depth: block.depth,
        });
        flat.dirty.extend(block.dirty);
    }
    flat
}

fn shift_item(item: &mut Item, dy: f32) {
    match item {
        Item::Line(line) => {
            line.y += dy;
            line.baseline += dy;
            for run in &mut line.runs {
                run.origin.y += dy;
            }
            for op in &mut line.unresolved {
                crate::flow::shift_op(op, dy);
            }
        }
        Item::Op(op) => crate::flow::shift_op(op, dy),
    }
}

fn remap_span(span: &mut Span, base: u32) {
    span.start = span.start.saturating_add(base);
}

fn remap_line(line: &mut LaidLine, base: u32) {
    remap_span(&mut line.glyphs, base);
    for run in &mut line.runs {
        remap_span(&mut run.glyphs, base);
    }
    for op in &mut line.unresolved {
        remap_op(op, base);
    }
}

fn remap_item(item: &mut Item, base: u32) {
    if let Item::Line(line) = item {
        remap_line(line, base);
    } else if let Item::Op(op) = item {
        remap_op(op, base);
    }
}

fn remap_op(op: &mut Op, base: u32) {
    match op {
        Op::GlyphRun(run) => remap_span(&mut run.glyphs, base),
        Op::Clip { ops, .. } => {
            for op in ops {
                remap_op(op, base);
            }
        }
        _ => {}
    }
}

use alloc::string::String;

use ebook_ir::{
    DisplayList, GlyphRun, Issue, IssueCode, LayoutResult, LineBox, NodeId, PointF, RectF, RunMap,
    SizeF, StyledDoc, Unresolved, UnresolvedReason, IR_VERSION,
};

use crate::paginate::{self, Plan, Unit};
use crate::{LayoutEnv, PageConstraint};

/// 投影所需的全部输入。`Flow` 已经是块级工作集；这里只负责把块摊成
/// 页/行/op/字形的 wire 视图，不再做任何排版判断。
pub(crate) struct Assembly<'a> {
    pub(crate) doc: &'a StyledDoc,
    pub(crate) env: &'a LayoutEnv<'a>,
    pub(crate) c: &'a PageConstraint,
    pub(crate) content: SizeF,
    pub(crate) flat: Flat,
    pub(crate) units: &'a [Unit],
    pub(crate) plan: &'a Plan,
    pub(crate) fit_h: f32,
    pub(crate) line_h: f32,
    pub(crate) flow_truncated: bool,
    pub(crate) flow_partial: bool,
    pub(crate) flush_bottom: bool,
    pub(crate) max_lines: usize,
    pub(crate) max_image_pixels: u64,
}

/// `Flat` → `LayoutResult`。页、行、op、字形的全局下标都在这里定下来。
pub(crate) fn assemble(a: Assembly<'_>) -> LayoutResult {
    let Assembly {
        doc,
        env,
        c,
        content,
        mut flat,
        units,
        plan,
        fit_h,
        line_h,
        flow_truncated,
        flow_partial,
        flush_bottom,
        max_lines,
        max_image_pixels,
    } = a;

    let mut image_pixels = 0u64;
    let mut image_nodes: Option<Vec<NodeId>> = None;

    let decoration_bounds: Vec<(f32, f32)> =
        flat.decorations.iter().map(paginate::op_bounds).collect();
    let mut flow_height = units.iter().map(|unit| unit.y + unit.h).fold(0.0, f32::max);
    for (y, h) in &decoration_bounds {
        flow_height = flow_height.max(y + h);
    }

    let mut ops: Vec<Op> = flat.decorations;
    let mut lines: Vec<LineBox> = Vec::new();
    let mut issues: Vec<Issue> = Vec::new();
    let mut truncated = flow_truncated || flow_partial;
    if flow_truncated {
        issues.push(Issue {
            node: doc.root,
            code: IssueCode::LimitExceeded,
            detail: Some(String::from("max_lines")),
        });
    }
    if plan.truncated {
        issues.push(Issue {
            node: doc.root,
            code: IssueCode::LimitExceeded,
            detail: Some(String::from("max_pages")),
        });
    }

    let mut flush = if flush_bottom {
        paginate::flush_scale(units, &plan.starts, fit_h, line_h)
    } else {
        Vec::new()
    };
    for (page, start) in plan.starts.iter().enumerate() {
        if page >= flush.len() {
            break;
        }
        let top = start.y;
        let bottom = top + content.h + start.extra;
        if decoration_bounds
            .iter()
            .any(|(y, h)| *y < bottom && y + h > top)
        {
            flush[page] = 0.0;
        }
    }

    let page_count = plan.starts.len();
    let mut page_line_from = alloc::vec![u32::MAX; page_count];
    let mut page_line_len = alloc::vec![0u32; page_count];
    let mut page_anchor: Vec<Option<ebook_ir::Anchor>> = alloc::vec![None; page_count];
    let mut page_has = alloc::vec![false; page_count];
    let mut page_shift_start = alloc::vec![0usize; page_count];
    let mut page_shift_len = alloc::vec![0u32; page_count];
    let mut shifts: Vec<ebook_ir::PageShift> = Vec::new();

    let mut shift = 0.0f32;
    let mut shift_page = u32::MAX;
    for (index, item) in flat.items.drain(..).enumerate() {
        if lines.len() >= max_lines {
            truncated = true;
            if !flow_truncated {
                issues.push(Issue {
                    node: doc.root,
                    code: IssueCode::LimitExceeded,
                    detail: Some(String::from("max_lines")),
                });
            }
            break;
        }
        let page = match plan.cut {
            Some(cut) if index >= cut => u32::MAX,
            _ => paginate::page_of(&plan.starts, index),
        };
        if page != shift_page {
            shift_page = page;
            shift = 0.0;
            if (page as usize) < page_count {
                page_shift_start[page as usize] = shifts.len();
            }
        } else if (page as usize) < page_count {
            if let Some(scale) = flush.get(page as usize).copied() {
                if scale > 0.0 && index > 0 {
                    let gap = units[index].y - (units[index - 1].y + units[index - 1].h);
                    if gap > 0.5 {
                        shift += gap * scale;
                    }
                }
            }
        }
        if (page as usize) < page_count {
            let page_index = page as usize;
            page_has[page_index] = true;
            if page_line_from[page_index] == u32::MAX {
                page_line_from[page_index] = lines.len() as u32;
            }
            if shift != 0.0 {
                let start = page_shift_start[page_index];
                let record =
                    shifts.last().map(|shift| shift.dy) != Some(shift) || shifts.len() == start;
                if record {
                    shifts.push(ebook_ir::PageShift {
                        y: units[index].y,
                        dy: shift,
                    });
                }
                page_shift_len[page_index] = (shifts.len() - start) as u32;
            }
        }
        match item {
            Item::Line(line) => {
                if (page as usize) < page_count {
                    let page_index = page as usize;
                    page_line_len[page_index] += 1;
                    if page_anchor[page_index].is_none() {
                        page_anchor[page_index] = line.anchor.clone();
                    }
                }
                for run in line.runs {
                    ops.push(Op::GlyphRun(GlyphRun {
                        font: run.font,
                        size: run.size,
                        color: run.color,
                        origin: run.origin,
                        glyphs: run.glyphs,
                        text: run.text,
                        dir: run.dir,
                        rotate: run.rotate,
                        weight: run.weight,
                        style: run.style,
                        underline: run.underline,
                    }));
                }
                for op in line.unresolved {
                    if let Op::Unresolved(unresolved) = &op {
                        issues.push(issue_of(unresolved));
                    }
                    ops.push(op);
                }
                if let Some(href) = line.link {
                    ops.push(Op::Link {
                        rect: RectF::new(line.x, line.y, line.w, line.h),
                        href,
                    });
                }
                lines.push(LineBox {
                    rect: RectF::new(line.x, line.y, line.w, line.h),
                    baseline: line.baseline,
                    dir: line.dir,
                    src: line.src,
                    anchor: line.anchor,
                    glyphs: line.glyphs,
                    node: line.node,
                });
            }
            Item::Op(Op::Image { id, rect, fit }) => {
                let size = env
                    .resources
                    .image_size(id)
                    .unwrap_or(SizeF::new(rect.w, rect.h));
                let pixels = (size.w.max(0.0) as u64).saturating_mul(size.h.max(0.0) as u64);
                if image_pixels.saturating_add(pixels) > max_image_pixels {
                    let node = crate::image_node(doc, &mut image_nodes, id);
                    issues.push(Issue {
                        node,
                        code: IssueCode::LimitExceeded,
                        detail: Some(String::from("max_image_pixels")),
                    });
                    ops.push(Op::Unresolved(Unresolved {
                        node,
                        rect,
                        reason: UnresolvedReason::SizeFromContent,
                    }));
                    truncated = true;
                } else {
                    image_pixels += pixels;
                    ops.push(Op::Clip {
                        rect,
                        ops: alloc::vec![Op::Image { id, rect, fit }],
                    });
                }
            }
            Item::Op(op) => {
                if let Op::Unresolved(unresolved) = &op {
                    issues.push(issue_of(unresolved));
                }
                ops.push(op);
            }
        }
    }

    let content_height = if truncated {
        lines
            .iter()
            .map(|line| line.rect.bottom())
            .fold(0.0f32, f32::max)
    } else {
        flow_height
    };

    let mut pages = Vec::new();
    for (index, start) in plan.starts.iter().enumerate() {
        if !page_has[index] {
            continue;
        }
        let from = page_line_from[index];
        let len = page_line_len[index];
        pages.push(ebook_ir::Page {
            index: pages.len() as u32,
            origin: PointF::new(0.0, start.y),
            size: SizeF::new(content.w, content.h + start.extra),
            inset: c.margin,
            lines: Span::new(from, len),
            shifts: Span::new(page_shift_start[index] as u32, page_shift_len[index]),
            anchor: page_anchor[index].take(),
        });
    }

    if truncated {
        let run_end = ops
            .iter()
            .filter_map(|op| match op {
                Op::GlyphRun(run) => Some(run.glyphs.end()),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let glyph_end = lines
            .iter()
            .map(|line| line.glyphs.end())
            .max()
            .unwrap_or(0)
            .max(run_end);
        flat.glyphs.truncate(glyph_end as usize);
    }

    LayoutResult {
        version: IR_VERSION,
        spine: doc.meta.spine,
        content_height,
        pages,
        shifts,
        pages_truncated: plan.truncated,
        display: DisplayList {
            ops,
            glyphs: flat.glyphs,
        },
        runs: RunMap { lines },
        blocks: flat.blocks,
        dirty: flat.dirty,
        issues,
        truncated,
    }
}

fn issue_of(unresolved: &Unresolved) -> Issue {
    let code = match unresolved.reason {
        UnresolvedReason::ImagePending => IssueCode::MissingImage,
        UnresolvedReason::FontMissing => IssueCode::MissingGlyph,
        UnresolvedReason::SizeFromContent => IssueCode::SizeFromContent,
    };
    Issue {
        node: unresolved.node,
        code,
        detail: None,
    }
}
