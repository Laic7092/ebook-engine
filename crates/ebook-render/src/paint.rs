use core::sync::atomic::{AtomicU64, Ordering};

use ebook_ir::{LayoutResult, Op, PointF, RenderError, Resources, Surface};

/// 一次绘制「还算不算数」：宿主开始画别的一块时把一个计数加一，正在画的那块
/// 拿着开始时的那个数；两个数不同，就是宿主已经不要它了。
///
/// 只在一张图解码之前问一次：解码是这条路上最贵的一步（几十毫秒），在它前面
/// 退出，锁就不用替一块没人看的带子握到画完。
#[derive(Clone, Copy)]
pub struct Cancel<'a> {
    generation: &'a AtomicU64,
    mine: u64,
}

impl<'a> Cancel<'a> {
    pub fn new(generation: &'a AtomicU64) -> Self {
        Self {
            generation,
            mine: generation.load(Ordering::Relaxed),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.generation.load(Ordering::Relaxed) != self.mine
    }
}

/// 一次窗口绘制怎么画。默认是老行为：整块、图也画。
#[derive(Clone, Copy, Default)]
pub struct WindowOptions<'a> {
    /// 跳过图片：图片的位置留纸色，一块带子只剩字形，几毫秒就画完。
    /// 图解好之后用 `skip_images = false` 重画同一块，读者看到的是「先字、
    /// 图随后」，而不是「先一张白纸」。
    pub skip_images: bool,
    /// 宿主已经换代就别再往下画（见 [`Cancel`]）。
    pub cancel: Option<Cancel<'a>>,
}

impl WindowOptions<'_> {
    /// 现在该不该跳过一张图：这一版本来就不画图，或者宿主已经不要了。
    fn skips_images(&self) -> bool {
        self.skip_images || self.cancel.is_some_and(|cancel| cancel.is_cancelled())
    }
}

pub fn paint(
    ir: &LayoutResult,
    page: u32,
    surface: &mut dyn Surface,
    res: &mut dyn Resources,
) -> Result<(), RenderError> {
    let page = ir.page(page).ok_or(RenderError::NoSuchPage(page))?;
    let origin = PointF::new(
        page.origin.x - page.inset.left,
        page.origin.y - page.inset.top,
    );
    surface.push_clip(ebook_ir::RectF::new(
        0.0,
        0.0,
        page.size.w + page.inset.horizontal(),
        page.size.h + page.inset.vertical(),
    ));
    // A page owns the flow from its own top to the next page's top, not the
    // whole of its content box: a page that ends early (a paragraph or forced
    // break) leaves the rest of `size.h` blank, and geometry alone cannot tell
    // those blank points from the next page's first lines. The page starts are
    // the layout's own partition, so they are the only correct boundary.
    let next = ir
        .pages
        .get(page.index as usize + 1)
        .map(|next| next.origin.y);
    paint_ops(
        ir,
        &ir.display.ops,
        surface,
        res,
        origin,
        Some(Band {
            top: page.origin.y,
            bottom: next.unwrap_or(page.origin.y + page.size.h),
        }),
        WindowOptions::default(),
        Some(page.index),
        None,
    );
    surface.pop_clip();
    // 后端可能在 `glyph_run*` 里只累积覆盖率（同色字形批一次合成），
    // 这一步把它落进像素。返回之后读像素的宿主不必自己收尾。
    surface.finish();
    Ok(())
}

/// 把排版流里从 `top` 开始的一段画到 surface：流坐标 `top` 落在 surface 的 y=0。
///
/// 单章瓦片用：surface 是一个瓦片（瓦片高度由宿主决定），`top` 是瓦片在
/// 本章流坐标里的起点。左右留白仍画进 surface（和分页模式一致）；上下留白
/// 不参与平移——宿主在滚动容器上自己留，瓦片之间才没有空白带。
/// 跨章瓦片走 [`paint_flow_part`]，一次画一章的一段。
///
/// **只画落在窗口里的 op**：窗口外的字形连光栅查询都不做，所以代价只跟
/// 瓦片高有关，不跟章高有关。窗口高由 `surface.size().h / surface.scale()`
/// 得出（见 [`Surface::scale`]）。
///
/// surface 不会被清空：调用方先清成纸色（`Engine::view_tile_with` 已经做了）。
///
/// `top` 是流坐标。分页模式下要原样画一页，传 `page.origin.y - page.inset.top`；
/// 连续流下 `page.origin.y` 就是 0，传瓦片的内容 y 即可。
pub fn paint_window(
    ir: &LayoutResult,
    page: u32,
    top: f32,
    surface: &mut dyn Surface,
    res: &mut dyn Resources,
) -> Result<(), RenderError> {
    paint_window_with(ir, page, top, surface, res, WindowOptions::default())
}

/// 同 [`paint_window`]，但可以只画字、或者中途收工。
///
/// 画出来的仍然是同一块：`skip_images` 只是把 `Op::Image` 换成什么都不画，
/// 字形、边框、链接的位置一个都不动，所以同一块位置上先画文字版、后画完整版
/// 是像素级的替换，不会错行。
pub fn paint_window_with(
    ir: &LayoutResult,
    page: u32,
    top: f32,
    surface: &mut dyn Surface,
    res: &mut dyn Resources,
    opts: WindowOptions<'_>,
) -> Result<(), RenderError> {
    let page = ir.page(page).ok_or(RenderError::NoSuchPage(page))?;
    let origin = PointF::new(page.origin.x - page.inset.left, top);
    let scale = surface.scale();
    let height = if scale.is_finite() && scale > 0.0 {
        surface.size().h / scale
    } else {
        surface.size().h
    };
    let band = if top.is_finite() && height.is_finite() && height > 0.0 {
        Some(Band {
            top,
            bottom: top + height,
        })
    } else {
        None
    };
    paint_ops(
        ir,
        &ir.display.ops,
        surface,
        res,
        origin,
        band,
        opts,
        None,
        None,
    );
    surface.finish();
    Ok(())
}

/// 把一章的 `[src_top, src_top + src_height)` 画到 surface 的 `dst_top`。
///
/// 连续滚动用：同一个 surface 上按段调用，段与段首尾相接。只遍历这个窗口
/// 内的 op；不 `finish`，由调用方在所有段画完后收尾。坐标仍是排版流坐标，
/// 平移只发生在这里。
#[allow(clippy::too_many_arguments)]
pub fn paint_flow_part(
    ir: &LayoutResult,
    page: u32,
    src_top: f32,
    src_height: f32,
    dst_top: f32,
    surface: &mut dyn Surface,
    res: &mut dyn Resources,
    opts: WindowOptions<'_>,
) -> Result<(), RenderError> {
    if !src_top.is_finite() || !src_height.is_finite() || !dst_top.is_finite() || src_height <= 0.0
    {
        return Ok(());
    }
    // `paint_ops` 用 `op - origin` 得到 surface 坐标：让 `src_top` 落在
    // `dst_top`，所以 origin.y = src_top - dst_top。
    paint_flow_band(
        ir,
        page,
        src_top - dst_top,
        (src_top, src_top + src_height),
        surface,
        res,
        opts,
    )
}

/// 只画流坐标落在 `band` 里的 op，但平移量与 [`paint_flow_part`] 整段画时**逐位
/// 相同**：`origin_top` 是落在 surface y=0 的那个流坐标，`band` 只决定选哪些 op。
///
/// 这是滚动帧脏矩形复用的接缝：位置没挪的那几条用上一帧的像素，只把露出来的
/// 一条交回来画。选 op 用的是「和这条带子有交集」，真正的边界由调用方在设备
/// 像素上 `push_clip`，所以一条 op 横跨接缝时，上半条和下半条各画一次、
/// 每个像素只被混合一次，结果与整段一次画完逐字节相同。
pub fn paint_flow_band(
    ir: &LayoutResult,
    page: u32,
    origin_top: f32,
    band: (f32, f32),
    surface: &mut dyn Surface,
    res: &mut dyn Resources,
    opts: WindowOptions<'_>,
) -> Result<(), RenderError> {
    let page = ir.page(page).ok_or(RenderError::NoSuchPage(page))?;
    if !origin_top.is_finite() || !band.0.is_finite() || !band.1.is_finite() {
        return Ok(());
    }
    let origin = PointF::new(page.origin.x - page.inset.left, origin_top);
    let band = Band {
        top: band.0,
        bottom: band.1,
    };
    paint_ops(
        ir,
        &ir.display.ops,
        surface,
        res,
        origin,
        Some(band),
        opts,
        None,
        None,
    );
    Ok(())
}

/// 预热一块带子里的图片：只解码进缓存，不画。
///
/// 画带子时解码一张全屏图要几十毫秒（整幅解码 + 面积平均降采样），而引擎
/// 一次只画一块。读者滑到那张图的那一刻，就是他等一次解码的那一刻。先按同样
/// 的窗口把图解出来放进 `res` 的缓存里，真正画的时候只剩一次拷贝。
///
/// 走的是和 [`paint_window`] 同一份 op 列表、同一个窗口判断，只有一点不同：
/// 裁剪块里的图也一起预热（裁剪影响的是像素，不是要解哪张图），这样一次
/// 预热就够画好几块带子。
pub fn prefetch_window(
    ir: &LayoutResult,
    page: u32,
    top: f32,
    height: f32,
    scale: f32,
    res: &mut dyn Resources,
) -> Result<usize, RenderError> {
    ir.page(page).ok_or(RenderError::NoSuchPage(page))?;
    if !top.is_finite() || !height.is_finite() || height <= 0.0 {
        return Ok(0);
    }
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let band = Band {
        top,
        bottom: top + height,
    };
    let mut warmed = 0;
    prefetch_ops(&ir.display.ops, band, scale, res, &mut warmed);
    Ok(warmed)
}

fn prefetch_ops(ops: &[Op], band: Band, scale: f32, res: &mut dyn Resources, warmed: &mut usize) {
    for op in ops {
        match op {
            Op::Image { id, rect, .. } => {
                if band.intersects(rect.y, rect.bottom()) {
                    // 和 `ScaledSurface` 转发给后端的是同一个尺寸，缓存键才对得上。
                    let target = ebook_ir::SizeF::new(rect.w * scale, rect.h * scale);
                    if res.image(*id, target).is_some() {
                        *warmed += 1;
                    }
                }
            }
            Op::Clip { ops, .. } => prefetch_ops(ops, band, scale, res, warmed),
            _ => {}
        }
    }
}

/// 排版流坐标里可见的一段 `[top, bottom)`。`None` 表示整页都要画。
#[derive(Clone, Copy, Debug)]
struct Band {
    top: f32,
    bottom: f32,
}

impl Band {
    /// 保守判断：与 `[top, bottom)` 有交集才画。
    fn intersects(self, top: f32, bottom: f32) -> bool {
        bottom > self.top && top < self.bottom
    }

    fn intersect(self, rect: ebook_ir::RectF) -> Option<Self> {
        let top = self.top.max(rect.y);
        let bottom = self.bottom.min(rect.bottom());
        (bottom > top).then_some(Self { top, bottom })
    }
}

/// 分页视图按「这条内容属于哪一页」筛 op，而不是像流视图那样按几何相交。
/// 字形/行内内容用起点（glyph run 用基线）判断；背景/边框是跨页装饰，
/// 仍然用相交，让每一页都画出自己那一段。
fn visible(band: Band, top: f32, bottom: f32, paged: bool) -> bool {
    if paged {
        top >= band.top - 0.5 && top < band.bottom
    } else {
        band.intersects(top, bottom)
    }
}

/// 一个 run 在流坐标里的纵向范围。`±2em` 足够覆盖升部、降部、下划线与
/// 合成斜体的切变，宁可比实际大一点：漏画是不可逆的，多画一个 run 只是
/// 让后端按 surface 边界裁像素（老行为）。
fn run_band(run: &ebook_ir::GlyphRun) -> (f32, f32) {
    let reach = run.size.abs().max(1.0) * 2.0;
    (run.origin.y - reach, run.origin.y + reach)
}

fn op_top(op: &Op) -> f32 {
    match op {
        Op::GlyphRun(run) => run.origin.y,
        Op::Rect { rect, .. } => rect.y,
        Op::Border(border) => border.rect.y,
        Op::Image { rect, .. } => rect.y,
        Op::Unresolved(u) => u.rect.y,
        Op::Clip { rect, .. } => rect.y,
        Op::Link { rect, .. } => rect.y,
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_ops(
    ir: &LayoutResult,
    ops: &[Op],
    surface: &mut dyn Surface,
    res: &mut dyn Resources,
    origin: PointF,
    band: Option<Band>,
    opts: WindowOptions<'_>,
    page: Option<u32>,
    fixed_shift: Option<f32>,
) {
    for op in ops {
        let shift =
            fixed_shift.unwrap_or_else(|| page.map_or(0.0, |page| ir.page_shift(page, op_top(op))));
        let draw_origin = PointF::new(origin.x, origin.y - shift);
        match op {
            Op::GlyphRun(run) => {
                if let Some(band) = band {
                    let (band_top, band_bottom) = run_band(run);
                    // 分页视图按“这一行属于哪一页”判断（用基线）；流视图按几何
                    // 相交判断（用 run 的上下界），窗口底边上露出的半行也要画。
                    //
                    // 分页视图用**未平移**的基线：页底齐平（`Page.shifts`）会把
                    // 行往下推，但归属哪一页仍由未平移的切点决定。用平移后的
                    // 基线判断，页尾被推过下一页起点的行会两边都不画。
                    let top = if page.is_some() {
                        run.origin.y
                    } else {
                        band_top
                    };
                    if !visible(band, top, band_bottom, page.is_some()) {
                        continue;
                    }
                }
                let glyphs = ir.display.glyph_slice(run.glyphs);
                // 平移交给后端，不再 clone 整个 `GlyphRun`（里面有一份 `text`）。
                let _glyph = ebook_ir::perf::scope(ebook_ir::perf::Phase::Glyph);
                surface.glyph_run_shifted(
                    run,
                    glyphs,
                    PointF::new(-draw_origin.x, -draw_origin.y),
                    res,
                );
            }
            Op::Rect { rect, color } => {
                if let Some(band) = band {
                    if !band.intersects(rect.y, rect.bottom()) {
                        continue;
                    }
                }
                let _rect = ebook_ir::perf::scope(ebook_ir::perf::Phase::Rect);
                surface.rect(rect.shifted(-draw_origin.x, -draw_origin.y), *color);
            }
            Op::Border(border) => {
                if let Some(band) = band {
                    let rect = border.rect;
                    if !band.intersects(rect.y, rect.bottom()) {
                        continue;
                    }
                }
                let _rect = ebook_ir::perf::scope(ebook_ir::perf::Phase::Rect);
                let mut moved = border.clone();
                moved.rect = border.rect.shifted(-draw_origin.x, -draw_origin.y);
                surface.border(&moved);
            }
            Op::Image { id, rect, fit } => {
                if let Some(band) = band {
                    if !visible(band, rect.y, rect.bottom(), page.is_some()) {
                        continue;
                    }
                }
                // 一张图要解几十毫秒，是滚动这条路上最贵的一步：先问一句
                // 还要不要它，不要就一个字都不解。
                if opts.skips_images() {
                    continue;
                }
                let _image = ebook_ir::perf::scope(ebook_ir::perf::Phase::Image);
                surface.image(*id, rect.shifted(-draw_origin.x, -draw_origin.y), *fit, res)
            }
            Op::Unresolved(u) => {
                if let Some(band) = band {
                    if !visible(band, u.rect.y, u.rect.bottom(), page.is_some()) {
                        continue;
                    }
                }
                let mut moved = u.clone();
                moved.rect = u.rect.shifted(-draw_origin.x, -draw_origin.y);
                surface.unresolved(&moved);
            }
            Op::Clip { rect, ops } => {
                let inner = match band {
                    Some(band) => {
                        if page.is_some() {
                            if !visible(band, rect.y, rect.bottom(), true) {
                                continue;
                            }
                            Some(band)
                        } else {
                            match band.intersect(*rect) {
                                Some(narrowed) => Some(narrowed),
                                // 整个裁剪块都在窗口外：连 push/pop 都不必做。
                                None => continue,
                            }
                        }
                    }
                    None => None,
                };
                surface.push_clip(rect.shifted(-draw_origin.x, -draw_origin.y));
                paint_ops(
                    ir,
                    ops,
                    surface,
                    res,
                    origin,
                    inner,
                    opts,
                    page,
                    Some(shift),
                );
                surface.pop_clip();
            }
            Op::Link { rect, href } => {
                if let Some(band) = band {
                    if !visible(band, rect.y, rect.bottom(), page.is_some()) {
                        continue;
                    }
                }
                surface.link(rect.shifted(-draw_origin.x, -draw_origin.y), href);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
    use alloc::vec;
    use ebook_ir::{
        BorderBox, Dir, DisplayList, EdgesF, Fit, FontId, GlyphRun, ImageId, LineBox, NoResources,
        Page, PageShift, RectF, Rgba8, Rotate, RunMap, SizeF, Span, IR_VERSION,
    };

    struct Recorder {
        runs: usize,
        size: SizeF,
    }

    impl Surface for Recorder {
        fn size(&self) -> SizeF {
            self.size
        }
        fn glyph_run(&mut self, _: &GlyphRun, _: &[ebook_ir::Glyph], _: &mut dyn Resources) {
            self.runs += 1;
        }
        fn rect(&mut self, _: RectF, _: Rgba8) {}
        fn border(&mut self, _: &BorderBox) {}
        fn image(&mut self, _: ImageId, _: RectF, _: Fit, _: &mut dyn Resources) {}
        fn unresolved(&mut self, _: &ebook_ir::Unresolved) {}
    }

    fn page(index: u32, origin_y: f32, lines: Span, shifts: Span) -> Page {
        Page {
            index,
            origin: PointF::new(0.0, origin_y),
            size: SizeF::new(100.0, 120.0),
            inset: EdgesF::all(0.0),
            lines,
            shifts,
            anchor: None,
        }
    }

    /// 页底齐平把最后一行往下推过下一页起点时，它仍应画在本页。
    ///
    /// 回归：渲染器曾用平移后的基线判断行属于哪一页，推过 `next.origin.y`
    /// 的行在本页被跳过、在下一页又因未平移基线在带外被跳过，整行消失。
    #[test]
    fn flush_shift_does_not_drop_the_last_line_of_a_page() {
        let run = GlyphRun {
            font: FontId::NONE,
            size: 10.0,
            color: Rgba8::BLACK,
            origin: PointF::new(0.0, 95.0),
            glyphs: Span::EMPTY,
            text: String::new(),
            dir: Dir::Ltr,
            rotate: Rotate::None,
            weight: 400,
            style: Default::default(),
            underline: false,
        };
        let line = LineBox {
            rect: RectF::new(0.0, 90.0, 100.0, 10.0),
            baseline: 95.0,
            dir: Dir::Ltr,
            src: Span::EMPTY,
            anchor: None,
            glyphs: Span::EMPTY,
            node: 0,
        };
        let ir = LayoutResult {
            version: IR_VERSION,
            spine: 0,
            content_height: 200.0,
            pages: vec![
                page(0, 0.0, Span::new(0, 1), Span::new(0, 1)),
                page(1, 100.0, Span::new(1, 0), Span::new(1, 0)),
            ],
            // 下一行起点是 100，最后一行基线 95，下移 10 → 105。
            shifts: vec![PageShift { y: 0.0, dy: 10.0 }],
            pages_truncated: false,
            display: DisplayList {
                ops: vec![Op::GlyphRun(run)],
                glyphs: vec![],
            },
            runs: RunMap { lines: vec![line] },
            blocks: vec![],
            dirty: vec![],
            issues: vec![],
            truncated: false,
        };
        let mut surface = Recorder {
            runs: 0,
            size: SizeF::new(100.0, 120.0),
        };
        let mut res = NoResources;
        paint(&ir, 0, &mut surface, &mut res).expect("paint");
        assert_eq!(
            surface.runs, 1,
            "flush shift pushed the last line out of the page band"
        );
    }
}
