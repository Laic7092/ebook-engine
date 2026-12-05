#![cfg_attr(not(test), no_std)]
extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use ebook_ir::{
    BorderBox, Fit, Glyph, GlyphBitmap, GlyphRun, ImageData, ImageId, LayoutResult, PointF, RectF,
    RenderError, Renderer, Resources, Rgba8, SizeF, Surface, Unresolved,
};

/// sRGB 编码值到线性光值的查表，单位 1/65535。
///
/// 由 `round(65535 * linear(c / 255))` 生成，linear 是 sRGB 的逆 EOTF。
/// 生成脚本在 `crates/ebook-raster/tests/coverage.rs` 的注释里给出。整数常量，
/// 不依赖 libm，跨平台逐字节一致。
const SRGB_DECODE: [u16; 256] = [
    0, 20, 40, 60, 80, 99, 119, 139, 159, 179, 199, 219, 241, 264, 288, 313, 340, 367, 396, 427,
    458, 491, 526, 562, 599, 637, 677, 718, 761, 805, 851, 898, 947, 997, 1048, 1101, 1156, 1212,
    1270, 1330, 1391, 1453, 1517, 1583, 1651, 1720, 1790, 1863, 1937, 2013, 2090, 2170, 2250, 2333,
    2418, 2504, 2592, 2681, 2773, 2866, 2961, 3058, 3157, 3258, 3360, 3464, 3570, 3678, 3788, 3900,
    4014, 4129, 4247, 4366, 4488, 4611, 4736, 4864, 4993, 5124, 5257, 5392, 5530, 5669, 5810, 5953,
    6099, 6246, 6395, 6547, 6700, 6856, 7014, 7174, 7335, 7500, 7666, 7834, 8004, 8177, 8352, 8528,
    8708, 8889, 9072, 9258, 9445, 9635, 9828, 10022, 10219, 10417, 10619, 10822, 11028, 11235,
    11446, 11658, 11873, 12090, 12309, 12530, 12754, 12980, 13209, 13440, 13673, 13909, 14146,
    14387, 14629, 14874, 15122, 15371, 15623, 15878, 16135, 16394, 16656, 16920, 17187, 17456,
    17727, 18001, 18277, 18556, 18837, 19121, 19407, 19696, 19987, 20281, 20577, 20876, 21177,
    21481, 21787, 22096, 22407, 22721, 23038, 23357, 23678, 24002, 24329, 24658, 24990, 25325,
    25662, 26001, 26344, 26688, 27036, 27386, 27739, 28094, 28452, 28813, 29176, 29542, 29911,
    30282, 30656, 31033, 31412, 31794, 32179, 32567, 32957, 33350, 33745, 34143, 34544, 34948,
    35355, 35764, 36176, 36591, 37008, 37429, 37852, 38278, 38706, 39138, 39572, 40009, 40449,
    40891, 41337, 41785, 42236, 42690, 43147, 43606, 44069, 44534, 45002, 45473, 45947, 46423,
    46903, 47385, 47871, 48359, 48850, 49344, 49841, 50341, 50844, 51349, 51858, 52369, 52884,
    53401, 53921, 54445, 54971, 55500, 56032, 56567, 57105, 57646, 58190, 58737, 59287, 59840,
    60396, 60955, 61517, 62082, 62650, 63221, 63795, 64372, 64952, 65535,
];

/// 线性光值（12 位索引）回到 sRGB 编码的查表。
///
/// 由 [`SRGB_DECODE`] 单调反推，4096 项，误差不超过一个编码。`const fn` 在
/// 编译期生成，不占运行时，也没有全局可变状态。
const SRGB_ENCODE: [u8; 4096] = build_encode_table();

const fn build_encode_table() -> [u8; 4096] {
    let mut out = [0u8; 4096];
    let mut code = 0usize;
    let mut index = 0usize;
    while code < 256 {
        // 下一个编码在线性空间里的起点，也是当前编码覆盖到的桶。
        let next = if code + 1 < 256 {
            (SRGB_DECODE[code + 1] as usize) / 16
        } else {
            4096
        };
        while index < next && index < 4096 {
            out[index] = code as u8;
            index += 1;
        }
        code += 1;
    }
    while index < 4096 {
        out[index] = 255;
        index += 1;
    }
    out
}

/// `65536 / a` 的定点倒数，用来把除法换成乘加。
const RECIP: [u32; 256] = build_recip_table();

const fn build_recip_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 1usize;
    while i < 256 {
        table[i] = (65536 + (i as u32) / 2) / (i as u32);
        i += 1;
    }
    table
}

/// 墨色与伽马修正。
///
/// 默认 `None`，混合、覆盖率都保持 sRGB 空间的既有行为，像素基线不变。
/// 打开后有两件事，都走查表、整数运算、跨平台逐字节一致：
///
/// - **墨色**：覆盖率对比度随墨色变深而增强，并在边缘做轻微生长。曲线取自
///   `layx/raster` 的 `Tone`（DirectWrite 的 grayscale 对比度 + CoreText 的
///   font smoothing）：几何光栅器只画轮廓，系统打印机还会补一层字重。
/// - **伽马**：混合在线性光空间做，而不是在 sRGB 编码值上直接插值。半透明
///   边缘的亮度因此线性，而不是偏暗。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tone {
    lut: [u8; 256],
    linear: bool,
}

/// 正文的默认字干生长。系统阅读器在正文字号上都会把边缘抬一点；
/// 太大就变成粗体，太小则中灰边缘仍然留着。
const BODY_GROW: f32 = 0.1;

impl Tone {
    /// 按墨色建对比度表，不做字干生长。
    pub fn ink(ink: Rgba8) -> Self {
        Self::ink_with_grow(ink, 0.0)
    }

    /// 正文的墨色修正：对比度之外，再把字干边缘的覆盖率抬一点。
    ///
    /// 只有对比度时，半覆盖的边缘会被压暗，但仍是中灰；缩到阅读字号，整页
    /// 看起来像蒙了一层灰。`grow` 把边缘覆盖率抬起来，同样的轮廓更实、中灰
    /// 像素更少。
    ///
    /// 这里不打开 [`Self::linear`]：线性光混合会把对比度抬起来的边缘又拉回
    /// 去，两者相抵（见 `layx/raster` 的实测），字反而更淡。
    pub fn text(ink: Rgba8) -> Self {
        Self::ink_with_grow(ink, BODY_GROW)
    }

    /// 按墨色建对比度表，`grow` 是边缘覆盖率增长（0..=1，0.5 处最强）。
    pub fn ink_with_grow(ink: Rgba8, grow: f32) -> Self {
        let luma = (0.30 * ink.r as f32 + 0.59 * ink.g as f32 + 0.11 * ink.b as f32) / 255.0;
        // 深墨吃满对比度，浅墨（比如夜纸上的白字）几乎不加。
        let contrast = 0.5 * (3.0 - 4.0 * luma).clamp(0.0, 1.0);
        let grow = grow.clamp(0.0, 1.0);
        let mut lut = [0u8; 256];
        let mut i = 0usize;
        while i < 256 {
            let a = i as f32 / 255.0;
            let mut v = a * (contrast + 1.0) / (a * contrast + 1.0);
            // 生长在覆盖率为一半处最强，在纸面与墨心处归零：像膨胀了的边缘，
            // 但不挪动字形。
            v += grow * (1.0 - (2.0 * v - 1.0).abs());
            let scaled = (v.min(1.0) * 255.0 + 0.5) as i32;
            lut[i] = scaled.clamp(0, 255) as u8;
            i += 1;
        }
        Self { lut, linear: false }
    }

    /// 打开线性光混合。只有不透明纸面（`a == 255`）走线性路径，
    /// 其余仍走直通道合成，避免把预乘误差带进半透明表面。
    pub fn linear(mut self) -> Self {
        self.linear = true;
        self
    }

    /// 修正一档覆盖率。纸面 0 与墨心 255 是固定点。
    pub fn coverage(&self, a: u8) -> u8 {
        self.lut[a as usize]
    }

    pub fn is_linear(&self) -> bool {
        self.linear
    }
}

#[derive(Clone, Debug)]
pub struct RgbaSurface {
    width: u32,
    height: u32,
    pixels: Vec<Rgba8>,
    /// 裁剪栈，每一项已经是整条栈的交集，只存像素中心的整数范围。
    clips: Vec<Clip>,
    tone: Option<Tone>,
    /// 这张表面的像素是否全部不透明。新建时是白纸（是）；只有 `clear`
    /// 铺了半透明底色才会变成否。字形混合快路径靠它省掉每像素的 `dst.a` 判断。
    opaque: bool,
    /// 覆盖字形的颜色：正文墨色由调用方定（夜纸上的浅色字），排版时的颜色
    /// （书里的黑色）只是默认。`None` 时用 `GlyphRun` 自己的颜色。
    ink: Option<Rgba8>,
    /// `Some(base)` 时 `ink` 只替换等于 `base` 的字形颜色（默认字色），
    /// 书里显式写的链接色/强调色保留；`None` 时替换全部。
    ink_base: Option<Rgba8>,
    /// 同色字形的覆盖率累积缓冲，1 字节/像素，与 `pixels` 同尺寸。
    ///
    /// 字形不是画一次混合一次，而是先按颜色把覆盖率并进这里（取最大值），
    /// 同一颜色整段文字结束、或遇到第一个非字形 op 时再一次性合成。
    /// 理由：同一像素被重叠字形覆盖时只混合一次，不再叠出偏暗的边缘；
    /// 覆盖率是幂等的（`max`），所以结果与绘制顺序无关。
    mask: Vec<u8>,
    /// `mask` 里非零像素的下标。合成时只走这一张表。
    ///
    /// 正文的覆盖率很稀（一页几百 KB 里只有 5%–10% 是墨），所以不能扫整个
    /// 包围盒：那会把“只碰沾墨像素”的开销变成“扫一遍正文区域”，实测能把
    /// 整页渲染从 0.49 ms 拽到 1.0 ms。每个下标只在 `mask` 从 0 变非零时入表，
    /// 因此合成时每个像素只会被处理一次——顺序无关。
    mask_ink_at: Vec<u32>,
    /// `mask` 里累积的是哪个颜色。`None` 表示没有待合成的覆盖率。
    mask_ink: Option<Rgba8>,
    /// 是否把同色字形先累积成覆盖率再合成，而不是逐字形立即混合。
    ///
    /// 默认关闭，因为**实测更慢**：正文的墨稀疏且几乎不重叠，批处理多一遍
    /// 目标缓冲往返，`480x640` 整页从 0.49 ms 变成 0.64 ms。
    /// 打开它换的是一个性质：重叠的同色字形只合成一次（`max` 幂等且交换），
    /// 因此结果与绘制顺序无关。想要「按瓦片/按任务并行光栅」或上 GPU 后端时
    /// 才需要这个性质。
    batch: bool,
}

/// 一个裁剪矩形的像素范围，`x1`/`y1` 是开区间。
///
/// 语义与逐像素的“中心点落在矩形内”一致：像素 `x` 的中心是 `x + 0.5`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Clip {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl Clip {
    fn from_rect(rect: RectF) -> Self {
        if rect.is_empty() {
            return Self {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            };
        }
        Self {
            x0: ceil_i(rect.x - 0.5),
            y0: ceil_i(rect.y - 0.5),
            x1: ceil_i(rect.right() - 0.5),
            y1: ceil_i(rect.bottom() - 0.5),
        }
    }

    fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }
}

impl RgbaSurface {
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            pixels: vec![Rgba8::WHITE; len],
            clips: Vec::new(),
            tone: None,
            opaque: true,
            ink: None,
            ink_base: None,
            // 只有打开字形批处理时才分配；默认逐字形混合用不到这张 1 字节/像素
            // 的缓冲，先不占内存。
            mask: Vec::new(),
            mask_ink_at: Vec::new(),
            mask_ink: None,
            batch: false,
        }
    }

    /// 复用一块已有的像素缓冲建造表面（长度不够 `width*height` 时补白）。
    ///
    /// `paper` 是这一次要铺的底色：缓冲里除了这一次要重画的带子，其余行都是
    /// 上一帧用同一种纸铺的，所以“整张是否不透明”由它决定。传错了只会让
    /// 混合多走一次 `dst.a` 判断，不会画错——但别猜。
    ///
    /// 缓冲内容当未知：调用方在画之前要把该清的行清掉（`clear_rows`）。
    pub fn from_pixels(width: u32, height: u32, mut pixels: Vec<Rgba8>, paper: Rgba8) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        pixels.resize(len, Rgba8::WHITE);
        Self {
            width,
            height,
            pixels,
            clips: Vec::new(),
            tone: None,
            opaque: paper.a == 255,
            ink: None,
            ink_base: None,
            mask: Vec::new(),
            mask_ink_at: Vec::new(),
            mask_ink: None,
            batch: false,
        }
    }

    /// 只把 `first..last` 这几行铺成 `color`。整屏重画才用 `clear`。
    ///
    /// `opaque` 只会因为这几十行变成假，不会变回真：其余行是什么我们不知道。
    pub fn clear_rows(&mut self, first: u32, last: u32, color: Rgba8) {
        self.flush_mask();
        let last = last.min(self.height);
        if first >= last {
            return;
        }
        let stride = self.width as usize;
        let start = first as usize * stride;
        let end = last as usize * stride;
        if end > self.pixels.len() {
            return;
        }
        self.pixels[start..end].fill(color);
        if color.a != 255 {
            self.opaque = false;
        }
    }

    /// 把整块像素上下平移 `skip` 行（正数向上、负数向下），重叠区间按
    /// memmove 处理。滚动时“没动的那些行”因此不用第二块缓冲。
    pub fn shift_rows(&mut self, skip: i64) {
        if skip == 0 {
            return;
        }
        self.flush_mask();
        let stride = self.width as usize;
        let rows = self.height as i64;
        let (dst, src, count) = if skip > 0 {
            if skip >= rows {
                return;
            }
            (
                0usize,
                skip as usize * stride,
                (rows - skip) as usize * stride,
            )
        } else {
            let into = -skip;
            if into >= rows {
                return;
            }
            (
                into as usize * stride,
                0usize,
                (rows - into) as usize * stride,
            )
        };
        if dst + count > self.pixels.len() || src + count > self.pixels.len() {
            return;
        }
        self.pixels.copy_within(src..src + count, dst);
    }

    /// 打开/关闭同色字形批处理。默认关闭（逐字形混合更快）。
    ///
    /// 打开后：同一颜色的字形（跨 run、跨行都算）先把覆盖率累积进一张
    /// 1 字节/像素的 mask，遇到换色或非字形 op 时一次性合成。好处是重叠字形
    /// 只混合一次，而且结果与绘制顺序无关（`max` 幂等且交换）。
    pub fn set_glyph_batching(&mut self, on: bool) {
        if self.batch == on {
            return;
        }
        // 切换前先把已经累积的合成掉，否则缓冲会在两种模式间丢失。
        self.flush_mask();
        self.batch = on;
    }

    pub fn glyph_batching(&self) -> bool {
        self.batch
    }

    pub fn from_page(page: &ebook_ir::Page) -> Self {
        Self::from_size(page.box_size())
    }

    pub fn from_size(size: SizeF) -> Self {
        Self::new(float_to_u32(size.w), float_to_u32(size.h))
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn pixels(&self) -> &[Rgba8] {
        &self.pixels
    }

    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgba8> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = y as usize * self.width as usize + x as usize;
        self.pixels.get(index).copied()
    }

    pub fn clear(&mut self, color: Rgba8) {
        // 底色必须在所有已累积的字形之下。
        self.flush_mask();
        self.pixels.fill(color);
        self.opaque = color.a == 255;
    }

    /// 设置墨色/伽马修正。`None`（默认）保持既有 sRGB 混合行为。
    pub fn set_tone(&mut self, tone: Option<Tone>) {
        self.flush_mask();
        self.tone = tone;
    }

    pub fn tone(&self) -> Option<Tone> {
        self.tone
    }

    pub fn with_tone(mut self, tone: Option<Tone>) -> Self {
        self.tone = tone;
        self
    }

    /// 让所有字形用这个颜色画，而不是排版时写进 `GlyphRun` 的那个。夜间的
    /// 浅色正文就是这么来的：排版只管几何，颜色在这一层定。
    ///
    /// 这是旧语义：作者显式写的颜色也一起换掉。要保留作者颜色用
    /// [`Self::set_ink_replacing`]。
    pub fn set_ink(&mut self, ink: Option<Rgba8>) {
        self.flush_mask();
        self.ink = ink;
        self.ink_base = None;
    }

    /// 只把等于 `base` 的字形换成 `ink`（默认字色），其它颜色原样保留。
    ///
    /// 夜间/米黄主题要的是「黑字换成浅色墨」而不是「整页一个颜色」：
    /// 书里的链接蓝、强调红不该被抹掉。
    pub fn set_ink_replacing(&mut self, ink: Option<Rgba8>, base: Rgba8) {
        self.flush_mask();
        self.ink = ink;
        self.ink_base = Some(base);
    }

    /// 字形实际使用的颜色。
    fn ink_for(&self, color: Rgba8) -> Rgba8 {
        match self.ink {
            Some(ink) if self.ink_base.is_none_or(|base| base == color) => ink,
            _ => color,
        }
    }

    pub fn ink(&self) -> Option<Rgba8> {
        self.ink
    }

    pub fn render_page(
        &mut self,
        ir: &LayoutResult,
        page: u32,
        res: &mut dyn Resources,
    ) -> Result<(), RenderError> {
        self.clear(Rgba8::WHITE);
        ebook_render::paint(ir, page, self, res)
    }

    pub fn to_ppm(&self) -> Vec<u8> {
        let mut header = String::new();
        let _ = write!(header, "P6\n{} {}\n255\n", self.width, self.height);
        let mut out = Vec::with_capacity(header.len() + self.pixels.len() * 3);
        out.extend_from_slice(header.as_bytes());
        for pixel in &self.pixels {
            out.push(pixel.r);
            out.push(pixel.g);
            out.push(pixel.b);
        }
        out
    }

    /// 打包成 RGBA8（每像素 4 字节，行优先，无填充）。
    ///
    /// 与 [`to_ppm`](Self::to_ppm) 同源：像素值完全相同，只是去掉 PPM 头。
    /// 宿主直接把这段字节交给 `ImageData` / `putImageData` 即可。
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for pixel in &self.pixels {
            out.extend_from_slice(&[pixel.r, pixel.g, pixel.b, pixel.a]);
        }
        out
    }

    /// 交还像素缓冲（`from_pixels` 的逆操作），供下一次复用。
    pub fn into_pixels(self) -> Vec<Rgba8> {
        self.pixels
    }

    /// 借出像素的 RGBA8 字节视图（零拷贝，`width * height * 4` 字节）。
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: `Rgba8` 是 `#[repr(C)]`、无填充的四个 `u8`，对齐要求 1；
        // 因此 `&[Rgba8]` 与 `&[u8]` 的内存布局相同。
        unsafe {
            core::slice::from_raw_parts(self.pixels.as_ptr() as *const u8, self.pixels.len() * 4)
        }
    }

    /// 消费 surface，直接把像素缓冲当作 RGBA8 字节返回。
    ///
    /// `Rgba8` 是 `#[repr(C)]` 的四个 `u8`，所以这里只换所有权，不做第二份
    /// 4 字节/像素的拷贝；整页导出因此少一次页面大小的分配。
    pub fn into_rgba(self) -> Vec<u8> {
        let mut pixels = core::mem::ManuallyDrop::new(self.pixels);
        let len = pixels.len().saturating_mul(4);
        let cap = pixels.capacity().saturating_mul(4);
        // SAFETY: `Rgba8` 是 `repr(C)`、无填充、四个 `u8`；`Vec<Rgba8>` 的
        // 分配布局与 `Vec<u8>` 相同。`ManuallyDrop` 保证原 Vec 不再释放。
        unsafe { Vec::from_raw_parts(pixels.as_mut_ptr() as *mut u8, len, cap) }
    }

    /// 当前生效的裁剪范围，已经与画布求过交。
    fn clip(&self) -> Clip {
        self.clips.last().copied().unwrap_or(Clip {
            x0: 0,
            y0: 0,
            x1: self.width as i64,
            y1: self.height as i64,
        })
    }

    fn put(&mut self, x: i64, y: i64, color: Rgba8) {
        let index = y as usize * self.width as usize + x as usize;
        let dst = self.pixels[index];
        let out = self.blend(dst, color);
        self.pixels[index] = out;
    }

    fn write(&mut self, x: i64, y: i64, color: Rgba8) {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return;
        }
        let clip = self.clip();
        if x < clip.x0 || x >= clip.x1 || y < clip.y0 || y >= clip.y1 {
            return;
        }
        self.put(x, y, color);
    }

    /// 填充整数矩形。先与画布、裁剪求交，再整行写：不透明色走 `fill`，
    /// 逐像素混合里没有除法；半透明才逐像素走混合。
    fn fill(&mut self, x0: i64, y0: i64, x1: i64, y1: i64, color: Rgba8) {
        if color.a == 0 {
            return;
        }
        // 非字形 op 落在字形之上还是之下由 op 顺序决定，先把累积的字形
        // 合成掉，跟逐 op 立即混合的语义一致。
        self.flush_mask();
        let clip = self.clip();
        let x0 = x0.max(0).max(clip.x0);
        let y0 = y0.max(0).max(clip.y0);
        let x1 = x1.min(self.width as i64).min(clip.x1);
        let y1 = y1.min(self.height as i64).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let width = self.width as usize;
        let start = x0 as usize;
        let end = x1 as usize;
        for y in y0..y1 {
            let row = y as usize * width;
            if color.a == 255 {
                self.pixels[row + start..row + end].fill(color);
            } else {
                for x in start..end {
                    let dst = self.pixels[row + x];
                    let out = self.blend(dst, color);
                    self.pixels[row + x] = out;
                }
            }
        }
    }

    fn fill_rect(&mut self, rect: RectF, color: Rgba8) {
        if rect.is_empty() {
            return;
        }
        self.fill(
            floor_i(rect.x),
            floor_i(rect.y),
            ceil_i(rect.right()),
            ceil_i(rect.bottom()),
            color,
        );
    }

    fn draw_glyph(&mut self, color: Rgba8, bitmap: &GlyphBitmap, x0: i64, y0: i64) {
        let w = bitmap.w as usize;
        let h = bitmap.h as usize;
        if w == 0 || h == 0 || bitmap.alpha.len() < w.saturating_mul(h) || color.a == 0 {
            return;
        }
        let gx = x0 + bitmap.left as i64;
        let gy = y0 + bitmap.top as i64;
        let clip = self.clip();
        let mut bx0 = 0i64;
        let mut bx1 = w as i64;
        let mut by0 = 0i64;
        let mut by1 = h as i64;
        bx0 = bx0.max(-gx).max(clip.x0 - gx);
        bx1 = bx1.min(self.width as i64 - gx).min(clip.x1 - gx);
        by0 = by0.max(-gy).max(clip.y0 - gy);
        by1 = by1.min(self.height as i64 - gy).min(clip.y1 - gy);
        if bx1 <= bx0 || by1 <= by0 {
            return;
        }
        if !self.batch {
            self.blend_glyph(color, bitmap, gx, gy, bx0, bx1, by0, by1);
            return;
        }
        // 只累积覆盖率，不碰 `pixels`：同色的一整段文字（甚至一整页）最后
        // 只扫一遍目标缓冲。换颜色则先把上一批合成掉。
        self.mask_collect(color);
        let width = self.width as usize;
        // `gx` 可以是负数（字形左边超到画布外），起点取裁剪后的 `gx + bx0`。
        let x_base = (gx + bx0) as usize;
        let bx_len = (bx1 - bx0) as usize;
        for by in by0..by1 {
            let row = by as usize * w;
            let dst_row = (gy + by) as usize * width + x_base;
            for step in 0..bx_len {
                let coverage = bitmap.alpha[row + (bx0 as usize + step)];
                if coverage == 0 {
                    continue;
                }
                let index = dst_row + step;
                // 取最大值：幂等、与顺序无关，重叠字形不会叠出双倍墨，
                // 也不破坏「串行与并行/不同遍历顺序逐像素相同」。
                if coverage > self.mask[index] {
                    if self.mask[index] == 0 {
                        self.mask_ink_at.push(index as u32);
                    }
                    self.mask[index] = coverage;
                }
            }
        }
    }

    /// 逐字形立即混合（默认）。
    ///
    /// 覆盖率为 0 的像素直接跳过，每张字形位图只扫自己的包围盒；一页的墨是
    /// 稀疏且几乎不重叠的，所以这是一次内存往返就能完成的最省写法。
    #[allow(clippy::too_many_arguments)]
    fn blend_glyph(
        &mut self,
        color: Rgba8,
        bitmap: &GlyphBitmap,
        gx: i64,
        gy: i64,
        bx0: i64,
        bx1: i64,
        by0: i64,
        by1: i64,
    ) {
        if self.tone.is_none() && self.opaque {
            return self.blend_glyph_opaque(color, bitmap, gx, gy, bx0, bx1, by0, by1);
        }
        let w = bitmap.w as usize;
        let tone = self.tone;
        let width = self.width as usize;
        for by in by0..by1 {
            let row = by as usize * w;
            let dst_row = (gy + by) as usize * width + (gx + bx0) as usize;
            let bx_len = (bx1 - bx0) as usize;
            for step in 0..bx_len {
                let mut coverage = bitmap.alpha[row + bx0 as usize + step];
                if coverage == 0 {
                    continue;
                }
                if let Some(tone) = tone {
                    coverage = tone.coverage(coverage);
                    if coverage == 0 {
                        continue;
                    }
                }
                let alpha = mul_alpha(color.a, coverage);
                if alpha == 0 {
                    continue;
                }
                let index = dst_row + step;
                if alpha == 255 {
                    self.pixels[index] = Rgba8::new(color.r, color.g, color.b, 255);
                } else {
                    let dst = self.pixels[index];
                    // 白纸 + 无色调是正文的常态：直接展开 `blend` 的
                    // 不透明目标分支，省掉每像素一次函数调用与色调判断。
                    if dst.a == 255 && tone.is_none() {
                        let inv = 255 - alpha;
                        let (a, inv) = (alpha as u32, inv as u32);
                        self.pixels[index] = Rgba8::new(
                            div255(color.r as u32 * a + dst.r as u32 * inv) as u8,
                            div255(color.g as u32 * a + dst.g as u32 * inv) as u8,
                            div255(color.b as u32 * a + dst.b as u32 * inv) as u8,
                            255,
                        );
                    } else {
                        let out = self.blend(dst, Rgba8::new(color.r, color.g, color.b, alpha));
                        self.pixels[index] = out;
                    }
                }
            }
        }
    }

    /// 白纸 + 无色调的快路径：目标像素一定不透明，于是不判 `dst.a`、不查
    /// `tone`，掩码与像素都按切片迭代（边界检查在循环外），每像素只剩一次
    /// 查表、一次乘加。
    #[allow(clippy::too_many_arguments)]
    fn blend_glyph_opaque(
        &mut self,
        color: Rgba8,
        bitmap: &GlyphBitmap,
        gx: i64,
        gy: i64,
        bx0: i64,
        bx1: i64,
        by0: i64,
        by1: i64,
    ) {
        if color.a == 0 || bx1 <= bx0 || by1 <= by0 {
            return;
        }
        // 正文墨色通常不透明：覆盖率本身就等于 alpha，省掉每字形一张 256 项
        // LUT（一页几百个字形时，建表比混合还贵）。`div255(255 * c) == c`，
        // 所以这条路径的输出与下面逐字节相同。
        if color.a == 255 {
            return self.blend_glyph_solid(color, bitmap, gx, gy, bx0, bx1, by0, by1);
        }
        // `color.a` 整条 run 不变：先把 256 种覆盖率对应的 alpha 算好。
        let mut lut = [0u8; 256];
        for (coverage, slot) in lut.iter_mut().enumerate() {
            *slot = mul_alpha(color.a, coverage as u8);
        }
        let w = bitmap.w as usize;
        let width = self.width as usize;
        let len = (bx1 - bx0) as usize;
        let (cr, cg, cb) = (color.r as u32, color.g as u32, color.b as u32);
        for by in by0..by1 {
            let src_start = by as usize * w + bx0 as usize;
            let src = &bitmap.alpha[src_start..src_start + len];
            let dst_start = (gy + by) as usize * width + (gx + bx0) as usize;
            let dst = &mut self.pixels[dst_start..dst_start + len];
            for (coverage, out) in src.iter().zip(dst.iter_mut()) {
                let alpha = lut[*coverage as usize] as u32;
                if alpha == 0 {
                    continue;
                }
                if alpha == 255 {
                    *out = Rgba8::new(color.r, color.g, color.b, 255);
                    continue;
                }
                let inv = 255 - alpha;
                *out = Rgba8::new(
                    div255(cr * alpha + out.r as u32 * inv) as u8,
                    div255(cg * alpha + out.g as u32 * inv) as u8,
                    div255(cb * alpha + out.b as u32 * inv) as u8,
                    255,
                );
            }
        }
    }

    /// 不透明墨色的快路径：覆盖率直接当 alpha，不建 LUT。
    ///
    /// 与 [`Self::blend_glyph_opaque`] 除查表外完全一致，输出逐字节相同。
    #[allow(clippy::too_many_arguments)]
    fn blend_glyph_solid(
        &mut self,
        color: Rgba8,
        bitmap: &GlyphBitmap,
        gx: i64,
        gy: i64,
        bx0: i64,
        bx1: i64,
        by0: i64,
        by1: i64,
    ) {
        let w = bitmap.w as usize;
        let width = self.width as usize;
        let len = (bx1 - bx0) as usize;
        let (cr, cg, cb) = (color.r as u32, color.g as u32, color.b as u32);
        for by in by0..by1 {
            let src_start = by as usize * w + bx0 as usize;
            let src = &bitmap.alpha[src_start..src_start + len];
            let dst_start = (gy + by) as usize * width + (gx + bx0) as usize;
            let dst = &mut self.pixels[dst_start..dst_start + len];
            for (coverage, out) in src.iter().zip(dst.iter_mut()) {
                let alpha = *coverage as u32;
                if alpha == 0 {
                    continue;
                }
                if alpha == 255 {
                    *out = Rgba8::new(color.r, color.g, color.b, 255);
                    continue;
                }
                let inv = 255 - alpha;
                *out = Rgba8::new(
                    div255(cr * alpha + out.r as u32 * inv) as u8,
                    div255(cg * alpha + out.g as u32 * inv) as u8,
                    div255(cb * alpha + out.b as u32 * inv) as u8,
                    255,
                );
            }
        }
    }

    /// 准备把 `color` 的覆盖率累积进 `mask`；颜色变了先把上一批合成掉。
    fn mask_collect(&mut self, color: Rgba8) {
        if self.mask_ink == Some(color) {
            return;
        }
        self.flush_mask();
        if self.mask.is_empty() {
            self.mask
                .resize(self.width as usize * self.height as usize, 0);
        }
        self.mask_ink = Some(color);
    }

    /// 把累积的同色覆盖率一次性合成进像素。
    ///
    /// 只走 `mask_ink_at`：每个沾墨像素只出现一次，所以这里既不用扫包围盒，
    /// 也不用担心顺序（每像素只合成一次，顺序不影响结果）。
    fn flush_mask(&mut self) {
        let Some(color) = self.mask_ink else {
            return;
        };
        self.mask_ink = None;
        if self.mask_ink_at.is_empty() {
            return;
        }
        let tone = self.tone;
        for &index in &self.mask_ink_at {
            let index = index as usize;
            let raw = self.mask[index];
            self.mask[index] = 0;
            // 墨色/伽马修正作用在覆盖率上，与逐字形混合时完全同一次查表。
            let coverage = match tone {
                Some(tone) => tone.coverage(raw),
                None => raw,
            };
            if coverage == 0 {
                continue;
            }
            let alpha = mul_alpha(color.a, coverage);
            if alpha == 0 {
                continue;
            }
            if alpha == 255 {
                self.pixels[index] = Rgba8::new(color.r, color.g, color.b, 255);
            } else {
                let dst = self.pixels[index];
                let out = self.blend(dst, Rgba8::new(color.r, color.g, color.b, alpha));
                self.pixels[index] = out;
            }
        }
        self.mask_ink_at.clear();
    }

    fn draw_dashes(&mut self, u: &Unresolved) {
        let rect = u.rect;
        if rect.is_empty() {
            return;
        }
        let x0 = floor_i(rect.x);
        let y0 = floor_i(rect.y);
        let x1 = ceil_i(rect.right()).saturating_sub(1);
        let y1 = ceil_i(rect.bottom()).saturating_sub(1);
        if x1 < x0 || y1 < y0 {
            return;
        }
        let color = Rgba8::new(0xcc, 0x00, 0x00, 255);
        let left = x0.max(0);
        let right = x1.min(self.width as i64 - 1);
        let top = y0.max(0);
        let bottom = y1.min(self.height as i64 - 1);
        if top <= bottom {
            for x in left..=right {
                if dash_on(x - x0) {
                    self.write(x, y0, color);
                    self.write(x, y1, color);
                }
            }
        }
        if left <= right {
            for y in top..=bottom {
                if dash_on(y - y0) {
                    self.write(x0, y, color);
                    self.write(x1, y, color);
                }
            }
        }
    }

    fn draw_placeholder(&mut self, rect: RectF) {
        if rect.is_empty() {
            return;
        }
        let x0 = ceil_i(rect.x);
        let y0 = ceil_i(rect.y);
        let x1 = floor_i(rect.right()).saturating_sub(1);
        let y1 = floor_i(rect.bottom()).saturating_sub(1);
        if x1 < x0 || y1 < y0 {
            return;
        }
        let left = x0.max(0);
        let top = y0.max(0);
        let right = x1.min(self.width as i64 - 1);
        let bottom = y1.min(self.height as i64 - 1);
        let hatch = Rgba8::new(0xd0, 0xd0, 0xd0, 255);
        let border = Rgba8::new(0x99, 0x99, 0x99, 255);
        if left <= right && top <= bottom {
            for y in top..=bottom {
                for x in left..=right {
                    if (x + y).rem_euclid(8) == 0 {
                        self.write(x, y, hatch);
                    }
                }
            }
        }
        if top <= bottom {
            for x in left..=right {
                if dash_on(x - x0) {
                    self.write(x, y0, border);
                    self.write(x, y1, border);
                }
            }
        }
        if left <= right {
            for y in top..=bottom {
                if dash_on(y - y0) {
                    self.write(x0, y, border);
                    self.write(x1, y, border);
                }
            }
        }
    }

    fn draw_image(&mut self, image: &ImageData, rect: RectF, fit: Fit) {
        if image.w == 0 || image.h == 0 || rect.is_empty() {
            return;
        }
        let need = (image.w as usize)
            .saturating_mul(image.h as usize)
            .saturating_mul(4);
        if image.rgba.len() < need {
            return;
        }
        let iw = image.w as f32;
        let ih = image.h as f32;
        // 三种 Fit 都是同一个采样映射，只是目标矩形的缩放与偏移不同。
        let (dw, dh, ox, oy) = match fit {
            Fit::Fill => (rect.w, rect.h, rect.x, rect.y),
            Fit::Contain => {
                let scale = (rect.w / iw).min(rect.h / ih);
                let dw = iw * scale;
                let dh = ih * scale;
                (
                    dw,
                    dh,
                    rect.x + (rect.w - dw) * 0.5,
                    rect.y + (rect.h - dh) * 0.5,
                )
            }
            Fit::Cover => {
                let scale = (rect.w / iw).max(rect.h / ih);
                let dw = iw * scale;
                let dh = ih * scale;
                (
                    dw,
                    dh,
                    rect.x + (rect.w - dw) * 0.5,
                    rect.y + (rect.h - dh) * 0.5,
                )
            }
        };
        if !(dw > 0.0 && dh > 0.0) {
            return;
        }
        let clip = self.clip();
        // 目标像素必须同时落在采样矩形、op 矩形、画布与裁剪里。
        let x0 = floor_i(ox).max(floor_i(rect.x)).max(0).max(clip.x0);
        let y0 = floor_i(oy).max(floor_i(rect.y)).max(0).max(clip.y0);
        let x1 = ceil_i(ox + dw)
            .min(ceil_i(rect.right()))
            .min(self.width as i64)
            .min(clip.x1);
        let y1 = ceil_i(oy + dh)
            .min(ceil_i(rect.bottom()))
            .min(self.height as i64)
            .min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        // 图片与字形共用目标缓冲，顺序由 op 决定：先把累积的字形合成掉。
        self.flush_mask();
        let width = self.width as usize;
        let scale_x = 256.0 * iw / dw;
        let scale_y = 256.0 * ih / dh;
        // 横向定点坐标只跟 dx 有关：预先算一行，别在 dy 循环里重复算。
        let fx: Vec<i64> = (x0..x1)
            .map(|dx| fixed_round((dx as f32 + 0.5 - ox) * scale_x - 128.0))
            .collect();
        for dy in y0..y1 {
            let fy = (dy as f32 + 0.5 - oy) * scale_y - 128.0;
            let fy = fixed_round(fy);
            let row = dy as usize * width;
            for (column, &fx) in fx.iter().enumerate() {
                let Some(color) = sample_bilinear(image, fx, fy) else {
                    continue;
                };
                let index = row + x0 as usize + column;
                let dst = self.pixels[index];
                let out = self.blend(dst, color);
                self.pixels[index] = out;
            }
        }
    }

    /// 源覆盖到目标的混合。`src.a` 已经乘过覆盖率，两条绘制路径
    /// （字形与图片）都只调这一处。
    fn blend(&self, dst: Rgba8, src: Rgba8) -> Rgba8 {
        let sa = src.a as u32;
        if sa == 0 {
            return dst;
        }
        if sa == 255 {
            return Rgba8::new(src.r, src.g, src.b, 255);
        }
        let da = dst.a as u32;
        if da == 255 {
            if let Some(tone) = self.tone {
                if tone.linear {
                    return blend_linear(dst, src, sa);
                }
            }
            let inv = 255 - sa;
            let r = div255(src.r as u32 * sa + dst.r as u32 * inv);
            let g = div255(src.g as u32 * sa + dst.g as u32 * inv);
            let b = div255(src.b as u32 * sa + dst.b as u32 * inv);
            return Rgba8::new(r as u8, g as u8, b as u8, 255);
        }
        // 半透明目标：预乘后合成，再解预乘。纸面不透明时上面的快速路径
        // 已经返回，这里只在离屏半透明表面上走到。
        let inv = 255 - sa;
        let da_scaled = div255(da * inv);
        let out_a = sa + da_scaled;
        if out_a == 0 {
            return Rgba8::TRANSPARENT;
        }
        let unpremultiply =
            |num: u32| -> u8 { ((num as u64 * RECIP[out_a as usize] as u64 + 32768) >> 16) as u8 };
        let r = unpremultiply(src.r as u32 * sa + dst.r as u32 * da_scaled);
        let g = unpremultiply(src.g as u32 * sa + dst.g as u32 * da_scaled);
        let b = unpremultiply(src.b as u32 * sa + dst.b as u32 * da_scaled);
        Rgba8::new(r, g, b, out_a as u8)
    }
}

impl RgbaSurface {
    /// 以 `origin` 为起点画一个 run。`glyph_run` / `glyph_run_shifted` 共用，
    /// 后者因此不需要为每个 run 复制 `GlyphRun`（含 `text`）。
    fn glyph_run_at(
        &mut self,
        run: &GlyphRun,
        glyphs: &[Glyph],
        origin: PointF,
        res: &mut dyn Resources,
    ) {
        let mut pen_x = origin.x;
        let baseline = origin.y;
        // 墨色只跟 run 有关，别在字形循环里重复算。
        let color = self.ink_for(run.color);
        for glyph in glyphs {
            let advance = glyph.dx;
            let pen_y = baseline + glyph.dy;
            // 整数部分是落点，小数部分是相位；两者一起交给资源层，
            // 位图边界与覆盖率都由相位决定，抖动时不会跳一个像素。
            let origin_x = floor_i(pen_x);
            let origin_y = floor_i(pen_y);
            let dx = pen_x - origin_x as f32;
            let dy = pen_y - origin_y as f32;
            if let Some(bitmap) = res.glyph_alpha_at(run.font, glyph.gid, run.size, dx, dy) {
                self.draw_glyph(color, &bitmap, origin_x, origin_y);
            }
            pen_x += advance;
        }
        if run.underline {
            // 下划线是 `GlyphRun` 的属性：宽度按已经结算好的 advance 求和，
            // 所以两端对齐撑开的字距也会跟着变长。
            let width = pen_x - origin.x;
            if width > 0.0 {
                let y = baseline + (run.size * 0.08).max(1.0);
                let height = (run.size * 0.055).max(1.0);
                let color = self.ink_for(run.color);
                self.fill_rect(RectF::new(origin.x, y, width, height), color);
            }
        }
    }

    /// 平移 + 缩放版的热路径：字号、advance、基线一起乘 `scale`，但不复制
    /// `GlyphRun` 或 glyph 表。调用方保证 `scale` 是有效的设备像素比。
    fn glyph_run_scaled_at(
        &mut self,
        run: &GlyphRun,
        glyphs: &[Glyph],
        origin: PointF,
        scale: f32,
        res: &mut dyn Resources,
    ) {
        let mut pen_x = origin.x;
        let baseline = origin.y;
        let size = run.size * scale;
        let color = self.ink_for(run.color);
        for glyph in glyphs {
            let advance = glyph.dx * scale;
            let pen_y = baseline + glyph.dy * scale;
            let origin_x = floor_i(pen_x);
            let origin_y = floor_i(pen_y);
            let dx = pen_x - origin_x as f32;
            let dy = pen_y - origin_y as f32;
            if let Some(bitmap) = res.glyph_alpha_at(run.font, glyph.gid, size, dx, dy) {
                self.draw_glyph(color, &bitmap, origin_x, origin_y);
            }
            pen_x += advance;
        }
        if run.underline {
            let width = pen_x - origin.x;
            if width > 0.0 {
                let y = baseline + (size * 0.08).max(1.0);
                let height = (size * 0.055).max(1.0);
                let color = self.ink_for(run.color);
                self.fill_rect(RectF::new(origin.x, y, width, height), color);
            }
        }
    }
}

impl Surface for RgbaSurface {
    fn size(&self) -> SizeF {
        SizeF::new(self.width as f32, self.height as f32)
    }

    fn glyph_run(&mut self, run: &GlyphRun, glyphs: &[Glyph], res: &mut dyn Resources) {
        let origin = run.origin;
        self.glyph_run_at(run, glyphs, origin, res);
    }

    fn glyph_run_shifted(
        &mut self,
        run: &GlyphRun,
        glyphs: &[Glyph],
        shift: PointF,
        res: &mut dyn Resources,
    ) {
        // 热路径：直接加平移，不 clone `GlyphRun`。
        let origin = run.origin.shifted(shift.x, shift.y);
        self.glyph_run_at(run, glyphs, origin, res);
    }

    fn glyph_run_scaled(
        &mut self,
        run: &GlyphRun,
        glyphs: &[Glyph],
        shift: PointF,
        scale: f32,
        res: &mut dyn Resources,
    ) {
        if !scale.is_finite() || scale <= 0.0 || (scale - 1.0).abs() <= f32::EPSILON {
            self.glyph_run_shifted(run, glyphs, shift, res);
            return;
        }
        let origin = PointF::new(
            (run.origin.x + shift.x) * scale,
            (run.origin.y + shift.y) * scale,
        );
        self.glyph_run_scaled_at(run, glyphs, origin, scale, res);
    }

    fn rect(&mut self, rect: RectF, color: Rgba8) {
        self.fill_rect(rect, color);
    }

    fn border(&mut self, border: &BorderBox) {
        let r = border.rect;
        let w = border.width;
        // 四条边互不重叠，半透明边框在拐角不会被混合两次。
        let top = RectF::new(r.x, r.y, r.w, w.top);
        let bottom = RectF::new(r.x, r.bottom() - w.bottom, r.w, w.bottom);
        let left = RectF::new(r.x, r.y + w.top, w.left, r.h - w.top - w.bottom);
        let right = RectF::new(
            r.right() - w.right,
            r.y + w.top,
            w.right,
            r.h - w.top - w.bottom,
        );
        for part in [top, bottom, left, right] {
            if !part.is_empty() {
                self.rect(part, border.color);
            }
        }
    }

    fn image(&mut self, id: ImageId, rect: RectF, fit: Fit, res: &mut dyn Resources) {
        let target = ebook_ir::SizeF::new(rect.w.max(1.0), rect.h.max(1.0));
        match res.image(id, target) {
            Some(image) => self.draw_image(&image, rect, fit),
            None => self.draw_placeholder(rect),
        }
    }

    fn unresolved(&mut self, unresolved: &Unresolved) {
        self.draw_dashes(unresolved);
    }

    fn push_clip(&mut self, rect: RectF) {
        let next = Clip::from_rect(rect);
        let merged = match self.clips.last() {
            Some(current) => current.intersect(next),
            None => next,
        };
        self.clips.push(merged);
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    /// 把最后一批同色字形合成进像素。`paint` / `paint_window` 返回前调用。
    fn finish(&mut self) {
        self.flush_mask();
    }
}

impl Renderer for RgbaSurface {
    fn render(
        &mut self,
        ir: &LayoutResult,
        page: u32,
        surface: &mut dyn Surface,
        res: &mut dyn Resources,
    ) -> Result<(), RenderError> {
        let size = surface.size();
        surface.rect(RectF::new(0.0, 0.0, size.w, size.h), Rgba8::WHITE);
        ebook_render::paint(ir, page, surface, res)
    }
}

/// 双线性采样。`fx`/`fy` 是 1/256 个 texel 的定点坐标，texel 中心在整数上。
///
/// 先在预乘空间插值，再解预乘：完全透明的texel 的 RGB 不参与平均，
/// 因此透明边缘不会把背景拉黑。混合权重是整数，解预乘用倒数表，没有除法。
#[inline]
fn sample_bilinear(image: &ImageData, fx: i64, fy: i64) -> Option<Rgba8> {
    let iw = image.w as i64;
    let ih = image.h as i64;
    let x = fx.div_euclid(256);
    let y = fy.div_euclid(256);
    let (x0, wx) = if x < 0 {
        (0i64, 0i64)
    } else if x >= iw - 1 {
        (iw - 1, 0)
    } else {
        (x, fx & 255)
    };
    let (y0, wy) = if y < 0 {
        (0i64, 0i64)
    } else if y >= ih - 1 {
        (ih - 1, 0)
    } else {
        (y, fy & 255)
    };
    let x1 = (x0 + 1).min(iw - 1);
    let y1 = (y0 + 1).min(ih - 1);
    let stride = image.w as usize * 4;
    let i00 = y0 as usize * stride + x0 as usize * 4;
    let i10 = y0 as usize * stride + x1 as usize * 4;
    let i01 = y1 as usize * stride + x0 as usize * 4;
    let i11 = y1 as usize * stride + x1 as usize * 4;
    let w00 = ((256 - wx) * (256 - wy)) as u32;
    let w10 = (wx * (256 - wy)) as u32;
    let w01 = ((256 - wx) * wy) as u32;
    let w11 = (wx * wy) as u32;
    let rgba = &image.rgba;
    let a00 = rgba[i00 + 3];
    let a10 = rgba[i10 + 3];
    let a01 = rgba[i01 + 3];
    let a11 = rgba[i11 + 3];

    // 不透明分支：省掉 alpha 的预乘/解预乘，但乘 255 再乘 RECIP[255] 的
    // 舍入过程与通用路径保持一致，输出逐字节相同。
    if a00 & a10 & a01 & a11 == 255 {
        let sum = |c: usize| -> u32 {
            rgba[i00 + c] as u32 * w00
                + rgba[i10 + c] as u32 * w10
                + rgba[i01 + c] as u32 * w01
                + rgba[i11 + c] as u32 * w11
        };
        let unweight = |s: u32| -> u8 {
            let premultiplied = (s.wrapping_mul(255).wrapping_add(32768)) >> 16;
            ((premultiplied * RECIP[255] + 32768) >> 16).min(255) as u8
        };
        return Some(Rgba8::new(
            unweight(sum(0)),
            unweight(sum(1)),
            unweight(sum(2)),
            255,
        ));
    }

    let mut acc_a = 0u64;
    let mut acc = [0u64; 3];
    for (index, weight) in [(i00, w00), (i10, w10), (i01, w01), (i11, w11)] {
        if weight == 0 {
            continue;
        }
        let alpha = rgba[index + 3] as u64;
        acc_a += alpha * weight as u64;
        for (channel, slot) in acc.iter_mut().enumerate() {
            *slot += rgba[index + channel] as u64 * alpha * weight as u64;
        }
    }
    if acc_a == 0 {
        return None;
    }
    let alpha = ((acc_a + 32768) >> 16) as u32;
    if alpha == 0 {
        return None;
    }
    let mut channel = [0u8; 3];
    for (slot, out) in acc.iter().zip(channel.iter_mut()) {
        let premultiplied = (*slot + 32768) >> 16;
        let straight = (premultiplied * RECIP[alpha as usize] as u64 + 32768) >> 16;
        *out = straight.min(255) as u8;
    }
    Some(Rgba8::new(channel[0], channel[1], channel[2], alpha as u8))
}

fn blend_linear(dst: Rgba8, src: Rgba8, sa: u32) -> Rgba8 {
    let inv = 255 - sa;
    let mix = |s: u8, d: u8| -> u8 {
        let linear =
            (SRGB_DECODE[s as usize] as u32 * sa + SRGB_DECODE[d as usize] as u32 * inv + 127)
                / 255;
        SRGB_ENCODE[(linear >> 4).min(4095) as usize]
    };
    Rgba8::new(mix(src.r, dst.r), mix(src.g, dst.g), mix(src.b, dst.b), 255)
}

/// 除以 255 的整数实现：`x` 最大 65025（255*255）时精确四舍五入。
fn div255(x: u32) -> u32 {
    let y = x + 128;
    (y + (y >> 8)) >> 8
}

fn mul_alpha(a: u8, b: u8) -> u8 {
    div255(a as u32 * b as u32) as u8
}

fn dash_on(value: i64) -> bool {
    value.rem_euclid(8) < 4
}

/// 浮点坐标四舍五入到 i64。
fn fixed_round(value: f32) -> i64 {
    floor_i(value + 0.5)
}

fn floor_i(value: f32) -> i64 {
    let truncated = value as i64;
    if truncated == i64::MIN {
        return truncated;
    }
    if truncated as f32 > value {
        truncated - 1
    } else {
        truncated
    }
}

fn ceil_i(value: f32) -> i64 {
    let truncated = value as i64;
    if truncated == i64::MAX {
        return truncated;
    }
    if (truncated as f32) < value {
        truncated + 1
    } else {
        truncated
    }
}

fn float_to_u32(value: f32) -> u32 {
    if value > 0.0 {
        ceil_i(value).max(0) as u32
    } else {
        0
    }
}
