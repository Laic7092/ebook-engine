use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::doc::ImageId;
use crate::font::FontId;
use crate::geom::{PointF, RectF, Rgba8, SizeF};
use crate::layout::{BorderBox, Fit, Glyph, GlyphRun, LayoutResult, Unresolved};

#[derive(Clone, Debug, PartialEq)]
pub struct GlyphBitmap {
    pub w: u16,
    pub h: u16,
    pub left: i16,
    pub top: i16,
    pub alpha: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageData {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub trait Resources {
    fn glyph_alpha(&mut self, font: FontId, gid: u16, px: f32) -> Option<Arc<GlyphBitmap>>;
    fn glyph_alpha_at(
        &mut self,
        font: FontId,
        gid: u16,
        px: f32,
        dx: f32,
        dy: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        let _ = (dx, dy);
        self.glyph_alpha(font, gid, px)
    }

    /// 取一张图片的像素。`target` 是页面实际要画的设备像素尺寸；
    /// 后端可以据此只解码/缓存够用的分辨率，而不是整张原图。
    fn image(&mut self, id: ImageId, target: SizeF) -> Option<Arc<ImageData>>;
}

pub struct NoResources;

impl Resources for NoResources {
    fn glyph_alpha(&mut self, _font: FontId, _gid: u16, _px: f32) -> Option<Arc<GlyphBitmap>> {
        None
    }

    fn image(&mut self, _id: ImageId, _target: SizeF) -> Option<Arc<ImageData>> {
        None
    }
}

pub trait Surface {
    fn size(&self) -> SizeF;

    /// 设备像素比例：`size()` 是设备像素，`1.0` 表示 `size()` 就是排版坐标。
    ///
    /// `paint_window` 用它把 surface 高换算回排版流坐标，从而只画窗口内的 op。
    /// 装饰型 surface（先乘比例再转给后端）应该覆盖它；光栅后端本身是 1:1。
    fn scale(&self) -> f32 {
        1.0
    }

    fn glyph_run(&mut self, run: &GlyphRun, glyphs: &[Glyph], res: &mut dyn Resources);

    /// 与 [`Surface::glyph_run`] 相同，但先把 `run.origin` 平移 `shift`。
    ///
    /// 默认实现会 clone `GlyphRun`（含 `text`），只是兼容性兑底；热路径上的
    /// 后端应该覆盖它，直接在绘制时加上平移，避免每帧为每个 run 复制字符串。
    fn glyph_run_shifted(
        &mut self,
        run: &GlyphRun,
        glyphs: &[Glyph],
        shift: PointF,
        res: &mut dyn Resources,
    ) {
        let mut moved = run.clone();
        moved.origin = run.origin.shifted(shift.x, shift.y);
        self.glyph_run(&moved, glyphs, res);
    }

    /// 平移并缩放一个 run：`run.origin` 加 `shift` 后乘 `scale`，字号与
    /// 每个字形的 advance 也乘 `scale`。
    ///
    /// 默认实现为了兼容性会复制 `GlyphRun`（含 `text`）和整条 glyph 表；
    /// 光栅后端覆盖它，直接按缩放后的数值光栅，热路径上不再为每个 run
    /// 分配两个临时数组。
    fn glyph_run_scaled(
        &mut self,
        run: &GlyphRun,
        glyphs: &[Glyph],
        shift: PointF,
        scale: f32,
        res: &mut dyn Resources,
    ) {
        if !scale.is_finite() || (scale - 1.0).abs() <= f32::EPSILON {
            self.glyph_run_shifted(run, glyphs, shift, res);
            return;
        }
        let mut moved = run.clone();
        moved.origin = PointF::new(
            (run.origin.x + shift.x) * scale,
            (run.origin.y + shift.y) * scale,
        );
        moved.size = run.size * scale;
        let scaled: Vec<Glyph> = glyphs
            .iter()
            .map(|glyph| Glyph {
                dx: glyph.dx * scale,
                dy: glyph.dy * scale,
                ..*glyph
            })
            .collect();
        self.glyph_run(&moved, &scaled, res);
    }

    fn rect(&mut self, rect: RectF, color: Rgba8);
    fn border(&mut self, border: &BorderBox);
    fn image(&mut self, id: ImageId, rect: RectF, fit: Fit, res: &mut dyn Resources);
    fn unresolved(&mut self, unresolved: &Unresolved);
    /// 链接热区。默认什么都不画：光栅后端保持透明，SVG 后端输出 `<a>`。
    fn link(&mut self, _rect: RectF, _href: &str) {}
    fn push_clip(&mut self, _rect: RectF) {}
    fn pop_clip(&mut self) {}

    /// 一页（或一次 `paint_window`）画完后的收尾。
    ///
    /// 后端可以把一批同色字形先累积成覆盖率、最后一次性合成，这时必须有
    /// 一个明确的收尾点把缓冲写进像素。`paint` / `paint_window` 在返回前
    /// 调用一次，所以在返回之后读像素的宿主不需要自己调。默认什么都不做。
    fn finish(&mut self) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderError {
    NoSuchPage(u32),
    EmptyDocument,
}

pub trait Renderer {
    fn render(
        &mut self,
        ir: &LayoutResult,
        page: u32,
        surface: &mut dyn Surface,
        res: &mut dyn Resources,
    ) -> Result<(), RenderError>;
}
