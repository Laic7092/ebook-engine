use core::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;

use ebook_ir::{
    FontDesc, FontId, FontSpec, FontStyle, GlyphBitmap, ImageData, ImageId, Resources, Store,
};
#[cfg(feature = "hyphen-en")]
use ebook_layout::English;
use ebook_layout::{shape_per_char, Hyphenator, ShapeGlyph, TextMeasurer};
use read_fonts::{
    model::glyph::outline::PathSink,
    ps::cff::CffFontRef,
    tables::{
        cmap::{CmapSubtable, EncodingRecord, PlatformId},
        glyf::{
            outline::{Outline, OutlineContext, PathContourStart, ScaleF32},
            Glyf,
        },
        gvar::GlyphVariationData,
        loca::{Loca, LocaGlyph},
        os2::SelectionFlags,
    },
    types::{F2Dot14, Fixed, GlyphId, Point as FontPoint},
    FontRef, TableProvider,
};

mod raster;
mod woff;
pub use woff::{FontLoadError, WoffKind};

const SYNTH_FLAG: u16 = 0x8000;
const SYNTH_BOLD: u16 = 0x1000;
const SYNTH_ITALIC: u16 = 0x2000;
const SYNTH_BASE_MASK: u16 = 0x0fff;
const SYNTH_SHEAR: f32 = 0.22;

/// 光栅缓存上限。超限就整体清空，而不是逐条淘汰：字位图比键大得多，
/// 记 LRU 顺序的收益不如直接把生命周期切成小段。清空后仍会重新填，
/// 长会话的内存因此有硬上限。
const RASTER_CACHE_MAX: usize = 4096;

/// 光栅缓存的字节上限。条数上限对 CJK 大字号不够：4096 张 64×64 的位图
/// 约 16 MB，而一个 96px 的汉字就能到 100×100。超过预算整体清空，保证
/// 长会话的内存有硬上限。
const RASTER_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// 整形缓存上限。同理，整段 run 的代价高于几个键，超限整体清空。
const SHAPE_CACHE_MAX: usize = 1024;
/// 整形缓存的字节上限（键 + 文本 + 字形序列）。
const SHAPE_CACHE_BYTES: usize = 4 * 1024 * 1024;

/// 光栅缓存的键。`FontId` 用逻辑 id 而不是 base face：合成粗体/斜体
/// 走同一份轮廓，但增益/切变之后的位图不同，不能共用条目。浮点按 bit
/// 入键，保证命中判定与逐字节结果一样严格（`-0.0`/`0.0` 也分开）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RasterKey {
    font: FontId,
    gid: u16,
    px: u32,
    dx: u32,
    dy: u32,
}

impl RasterKey {
    fn new(font: FontId, gid: u16, px: f32, dx: f32, dy: f32) -> Self {
        Self {
            font,
            gid,
            px: px.to_bits(),
            dx: dx.to_bits(),
            dy: dy.to_bits(),
        }
    }
}

/// 整形缓存的键。文本和语言都在里面：同样的字节在不同 `locl` 语言下
/// 可能得到不同的字形；字号按 bit 入键，避免 `-0.0`/`0.0` 之类混用。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ShapeKey {
    font: FontId,
    size: u32,
    text: String,
    lang: Option<String>,
}

impl ShapeKey {
    fn new(font: FontId, size: f32, text: &str, lang: Option<&str>) -> Self {
        Self {
            font,
            size: size.to_bits(),
            text: text.to_owned(),
            lang: lang.map(str::to_owned),
        }
    }
}

/// 一次失败的字体加载。`FontBook` 保留最近所有失败，宿主可以取走显示；
/// 失败不会阻止其它字体或排版，只是不再静默丢弃。
#[derive(Clone, Debug, PartialEq)]
pub struct FontDiagnostic {
    pub desc: FontDesc,
    pub error: FontLoadError,
}

impl fmt::Display for FontDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.desc.family.is_empty() {
            write!(f, "字体加载失败: {}", self.error)
        } else {
            write!(
                f,
                "字体 {:?}（weight {}）加载失败: {}",
                self.desc.family, self.desc.weight, self.error
            )
        }
    }
}

struct Metrics {
    desc: FontDesc,
    /// 度量、cmap 与轮廓都从这份字节读取；harfrust 也共享同一个 Arc，
    /// 不会为整形再复制一遍几十 MB 的 CJK 字体。
    bytes: Arc<Vec<u8>>,
    /// 已经解析过的 read-fonts 面。`FontRef` 只是表目录 + 切片，不复制字体
    /// 字节；借用的数据由同一个 `Metrics` 的 `bytes` 持有。
    ///
    /// 这是 `'static` 延长：`Metrics` 不移动 `Arc` 的堆分配，`face` 也不会
    /// 逃出 `Metrics`。每次光栅化重新 `FontRef::from_index` 会重复解析表目录，
    /// 对逐字形的热路径是纯浪费。
    face: FontRef<'static>,
    /// read-fonts 的 owning `Font`。它自带 shaping/layout 缓存，
    /// 必须在 `FontBook` 生命周期内复用；每次 `shape` 重建会丢掉这份缓存。
    /// `None` 表示 read-fonts 读不了这份数据，此时退回逐字。
    hb_font: Option<harfrust::Font>,
    units_per_em: f32,
    ascender: f32,
    descender: f32,
    advances: Vec<u16>,
    /// Unicode cmap 子表，按记录顺序、按偏移去重。
    ///
    /// 不预先展开成 `(code, gid)` 表：那要把每个子表的所有码位走一遍再排序，
    /// 700 KB 的字体光这一步就占 280 µs，而排版真正查的码位只有正文里出现的
    /// 那些。read-fonts 的 `map_codepoint` 本身就是二分，命中路径不比排序后的
    /// `Vec` 慢。多份子表的语义与原来一致：任一子表映射到非 0 字形即可。
    cmaps: Vec<CmapSubtable<'static>>,
    /// 字体内容摘要（`desc` + 长度 + 首尾 64 字节），跨会话缓存的键成分。
    digest: u64,
}

impl core::fmt::Debug for Metrics {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Metrics")
            .field("desc", &self.desc)
            .field("bytes", &self.bytes.len())
            .field("units_per_em", &self.units_per_em)
            .field("ascender", &self.ascender)
            .field("descender", &self.descender)
            .field("advances", &self.advances.len())
            .field("cmaps", &self.cmaps.len())
            .field("digest", &self.digest)
            .finish()
    }
}

impl Metrics {
    fn parse(desc: FontDesc, bytes: Vec<u8>) -> Result<Self, FontLoadError> {
        let bytes = woff::unpack(bytes)?;
        let bytes = Arc::new(bytes);
        let font =
            FontRef::from_index(bytes.as_slice(), 0).map_err(|_| FontLoadError::InvalidFont)?;
        // SAFETY: `font` 借用的 `bytes` 随后被移入 `Metrics.bytes`（`Arc` 的堆
        // 分配不随 `Metrics` 移动），且 `face` 只在 `Metrics` 存活期间使用。
        let face: FontRef<'static> = unsafe { core::mem::transmute(font.clone()) };
        // 与原实现一致：head/hhea/maxp 是必需表，head 的 upem 和 loca 格式
        // 还必须在合法范围内。
        let head = font.head().map_err(|_| FontLoadError::InvalidFont)?;
        let units_per_em = head.units_per_em();
        if !(16..=16384).contains(&units_per_em) || !matches!(head.index_to_loc_format(), 0 | 1) {
            return Err(FontLoadError::InvalidFont);
        }
        let units_per_em = units_per_em as f32;
        font.hhea().map_err(|_| FontLoadError::InvalidFont)?;
        let maxp = font.maxp().map_err(|_| FontLoadError::InvalidFont)?;
        if maxp.num_glyphs() == 0 {
            return Err(FontLoadError::InvalidFont);
        }
        let (ascender, descender) = line_metrics(&font).ok_or(FontLoadError::InvalidFont)?;
        // harfrust 与度量/轮廓共用同一份字节，只克隆 Arc，不拷贝。
        let source: Arc<dyn AsRef<[u8]> + Send + Sync> = bytes.clone();
        let hb_font = harfrust::Font::new(source, 0);
        let hmtx = font.hmtx().ok();
        let advances = (0..maxp.num_glyphs())
            .map(|gid| {
                hmtx.as_ref()
                    .and_then(|table| table.advance(GlyphId::new(gid as u32)))
                    .unwrap_or(0)
            })
            .collect();
        // `face` 的 `'static` 只延长了借用，子表仍然指向 `bytes`。
        let cmaps = unicode_cmaps(&face);
        let digest = face_digest(&desc, &bytes);
        Ok(Self {
            desc,
            bytes,
            face,
            hb_font,
            units_per_em,
            ascender,
            descender,
            advances,
            cmaps,
            digest,
        })
    }

    fn glyph(&self, ch: char) -> u16 {
        let code = ch as u32;
        for subtable in &self.cmaps {
            let Some(gid) = subtable.map_codepoint(code) else {
                continue;
            };
            let gid = gid.to_u32();
            if gid != 0 && gid <= u16::MAX as u32 {
                return gid as u16;
            }
        }
        0
    }

    fn advance(&self, ch: char) -> f32 {
        let gid = self.glyph(ch);
        if gid == 0 {
            return 0.0;
        }
        self.advances.get(gid as usize).copied().unwrap_or(0) as f32 / self.units_per_em
    }
}

/// 整形计划缓存：`(font, direction, script, language)` → 编译好的 `ShapePlan`。
///
/// `ShapePlan` 是**拥有所有权的**（不含借用），所以可以安全地长期保存。
/// 它的构造要遍历 GSUB/GPOS 的特性表，是每条 run 的固定成本；中文书的
/// 回退字体切换会把段落切成很多 run，这一项能占到整章排版时间的一半。
type PlanKey = (
    u16,
    harfrust::Direction,
    Option<harfrust::Script>,
    Option<harfrust::Language>,
);

#[derive(Default)]
struct Plans(RefCell<HashMap<PlanKey, harfrust::ShapePlan>>);

impl fmt::Debug for Plans {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Plans")
            .field(&self.0.borrow().len())
            .finish()
    }
}

#[derive(Debug, Default)]
pub struct FontBook {
    faces: Vec<Metrics>,
    /// 加载失败的字体。与 `faces` 分开，失败不会占用 `FontId`，也不会改变
    /// fallback 顺序；宿主可以读出来显示，避免坏 woff 静默消失。
    diagnostics: Vec<FontDiagnostic>,
    /// 文档语言（BCP-47 前缀，如 `zh` / `ja` / `en`）。
    ///
    /// 排版层的 `TextMeasurer::shape` 拿不到 `DocMeta`，所以语言由宿主在排版前
    /// 注入；没设置时按字形猜（见 [`guess_language`]），猜不到就不设，
    /// harfrust 会把脚本留成 `Zyyy`。
    lang: Option<String>,
    /// 内置英文断字词典（`hyphen-en` feature）。零大小类型，`hyphenator()` 借出去；
    /// 没有这个 feature 时字段不存在，`hyphenator()` 返回 `None`。
    #[cfg(feature = "hyphen-en")]
    english: English,
    /// 字形光栅缓存，绑定 `FontBook` 生命周期；不放进全局/`thread_local`。
    /// `RefCell` 让 `&self` 的 `Resources::glyph_alpha_at` 也能写缓存。
    rasters: RefCell<BTreeMap<RasterKey, Option<Arc<GlyphBitmap>>>>,
    /// 光栅缓存的近似字节数，与 `rasters` 同步维护。
    raster_bytes: Cell<usize>,
    /// 整形缓存，值保存 `shape` 写入 `out` 的字形序列与返回的 advance。
    shapes: RefCell<BTreeMap<ShapeKey, (f32, Vec<ShapeGlyph>)>>,
    /// 整形缓存的近似字节数，与 `shapes` 同步维护。
    shape_bytes: Cell<usize>,
    /// 真正调用 harfrust 的次数与累计入参字节数（缓存命中不计）。
    /// 只用于诊断与基准：它回答“一个章节到底整形了几次”。
    shape_calls: Cell<u64>,
    shape_input_bytes: Cell<u64>,
    /// 每 `(字体, 方向, 脚本, 语言)` 编译一次整形计划；见 [`Plans`]。
    plans: Plans,
    /// 复用的 harfrust 缓冲：一次整形一条 run，`clear` 比新建省分配。
    shape_buffer: RefCell<harfrust::Buffer>,
}

impl FontBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// 自上次 [`Self::reset_shape_counters`] 以来，真正进入 harfrust 的整形次数。
    pub fn shape_calls(&self) -> u64 {
        self.shape_calls.get()
    }

    /// 这些整形调用累计读入的 UTF-8 字节数。
    pub fn shape_input_bytes(&self) -> u64 {
        self.shape_input_bytes.get()
    }

    pub fn reset_shape_counters(&self) {
        self.shape_calls.set(0);
        self.shape_input_bytes.set(0);
    }

    pub fn add(&mut self, bytes: Vec<u8>) -> Option<FontId> {
        self.add_face(FontDesc::default(), bytes)
    }

    /// 可诊断版本的 [`Self::add`]。
    pub fn try_add(&mut self, bytes: Vec<u8>) -> Result<FontId, FontLoadError> {
        self.try_add_face(FontDesc::default(), bytes)
    }

    pub fn add_face(&mut self, desc: FontDesc, bytes: Vec<u8>) -> Option<FontId> {
        self.try_add_face(desc, bytes).ok()
    }

    /// 可诊断版本：失败时返回具体原因，同时记入 [`Self::diagnostics`]。
    pub fn try_add_face(
        &mut self,
        desc: FontDesc,
        bytes: Vec<u8>,
    ) -> Result<FontId, FontLoadError> {
        let mut desc = desc;
        if desc.weight == 0 {
            desc.weight = 400;
        }
        let metrics = match Metrics::parse(desc.clone(), bytes) {
            Ok(metrics) => metrics,
            Err(error) => {
                self.diagnostics.push(FontDiagnostic {
                    desc,
                    error: error.clone(),
                });
                return Err(error);
            }
        };
        let id = FontId(self.faces.len() as u16);
        self.faces.push(metrics);
        // 新 face 会改变后续 select/fallback 的候选集。旧逻辑 `FontId` 仍指向
        // 原来的 base face，本身不会串味，但候选集变化后旧缓存已不再代表
        // “当前 FontBook 的结果”，直接清空最稳。
        self.clear_caches();
        Ok(id)
    }

    /// 加载失败的字体，按发生顺序。成功的字体不在这里。
    pub fn diagnostics(&self) -> &[FontDiagnostic] {
        &self.diagnostics
    }

    /// 取走诊断。宿主通常在一次批量加载后调用一次，避免重复显示。
    pub fn take_diagnostics(&mut self) -> Vec<FontDiagnostic> {
        core::mem::take(&mut self.diagnostics)
    }

    pub fn add_with_desc(&mut self, desc: FontDesc, bytes: Vec<u8>) -> Option<FontId> {
        self.add_face(desc, bytes)
    }

    pub fn add_styled(
        &mut self,
        family: &str,
        weight: u16,
        style: FontStyle,
        bytes: Vec<u8>,
    ) -> Option<FontId> {
        self.try_add_styled(family, weight, style, bytes).ok()
    }

    /// 可诊断版本的 [`Self::add_styled`]。
    pub fn try_add_styled(
        &mut self,
        family: &str,
        weight: u16,
        style: FontStyle,
        bytes: Vec<u8>,
    ) -> Result<FontId, FontLoadError> {
        self.try_add_face(
            FontDesc {
                family: family.into(),
                weight,
                style,
            },
            bytes,
        )
    }

    /// 设置文档语言，只影响 OpenType 的 `locl` 之类的语言相关替换。
    pub fn set_language(&mut self, lang: Option<&str>) {
        self.lang = lang.map(|value| value.to_ascii_lowercase());
        // 语言进整形键，理论上换语言会自然落到新键；但旧语言的条目不再有用，
        // 而且清空后不会让长会话因为来回切语言而积累两份缓存。
        self.shapes.borrow_mut().clear();
        self.shape_bytes.set(0);
    }

    /// 丢掉字形/整形缓存。宿主收到内存警告时调用；字体字节本身不动。
    pub fn clear_caches(&self) {
        self.rasters.borrow_mut().clear();
        self.shapes.borrow_mut().clear();
        self.plans.0.borrow_mut().clear();
        self.raster_bytes.set(0);
        self.shape_bytes.set(0);
    }

    /// 当前字形/整形缓存的近似字节数。
    pub fn cache_bytes(&self) -> usize {
        self.raster_bytes
            .get()
            .saturating_add(self.shape_bytes.get())
    }

    pub fn language(&self) -> Option<&str> {
        self.lang.as_deref()
    }

    pub fn len(&self) -> usize {
        self.faces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    pub fn desc(&self, id: FontId) -> Option<&FontDesc> {
        self.faces
            .get(self.real_index(id)?)
            .map(|metrics| &metrics.desc)
    }

    pub fn select(&self, spec: &FontSpec) -> FontId {
        if self.faces.is_empty() {
            return spec.font;
        }
        let mut chosen = None;
        for family in spec.families.iter() {
            if let Some(index) = self.best(Some(family.as_str()), None, spec.weight, spec.style) {
                chosen = Some(index);
                break;
            }
        }
        let index = chosen
            .or_else(|| self.best(None, None, spec.weight, spec.style))
            .unwrap_or(0);
        self.synthesize(FontId(index as u16), spec.weight, spec.style)
    }

    pub fn select_char(&self, spec: &FontSpec, ch: char) -> FontId {
        if self.faces.is_empty() {
            return spec.font;
        }
        if !spec.families.is_empty() {
            for family in spec.families.iter() {
                if let Some(index) =
                    self.best(Some(family.as_str()), Some(ch), spec.weight, spec.style)
                {
                    return self.synthesize(FontId(index as u16), spec.weight, spec.style);
                }
            }
            return self.select(spec);
        }
        match self.best(None, Some(ch), spec.weight, spec.style) {
            Some(index) => self.synthesize(FontId(index as u16), spec.weight, spec.style),
            None => self.select(spec),
        }
    }

    pub fn base_font(&self, id: FontId) -> FontId {
        FontId(self.real_index(id).unwrap_or(id.0 as usize) as u16)
    }

    pub fn is_synthetic(&self, id: FontId) -> bool {
        id.0 & SYNTH_FLAG != 0
    }

    pub fn is_synthetic_bold(&self, id: FontId) -> bool {
        self.is_synthetic(id) && id.0 & SYNTH_BOLD != 0
    }

    pub fn is_synthetic_italic(&self, id: FontId) -> bool {
        self.is_synthetic(id) && id.0 & SYNTH_ITALIC != 0
    }

    /// 把 face 换成“同一 family 的合成粗体”（已经是粗体时原样返回）。
    ///
    /// 排版层按 CSS `font-weight` 选 face，宿主级的“全局加粗”开关则没有 CSS 来源：
    /// 它只能作用在绘制阶段，而绘制只拿到 `FontId`。这个方法就是那条转换。
    /// 与 `is_synthetic_bold` 对称，不引入新的状态。
    pub fn bold_face(&self, id: FontId) -> FontId {
        let base = self.base_font(id);
        let Some(metrics) = self.faces.get(base.0 as usize) else {
            return id;
        };
        if metrics.desc.weight >= 600 {
            return id;
        }
        // 保留 italic 位：斜体合成与粗体合成共用同一个 id 空间。
        let kept = id.0 & (SYNTH_BASE_MASK | SYNTH_ITALIC);
        FontId(SYNTH_FLAG | SYNTH_BOLD | kept)
    }

    fn synthesize(&self, base: FontId, weight: u16, style: FontStyle) -> FontId {
        if base.0 > SYNTH_BASE_MASK {
            return base;
        }
        let Some(metrics) = self.faces.get(base.0 as usize) else {
            return base;
        };
        let bold = weight >= 600 && metrics.desc.weight < 600;
        let italic = matches!(style, FontStyle::Italic | FontStyle::Oblique)
            && metrics.desc.style == FontStyle::Normal;
        if !bold && !italic {
            return base;
        }
        let mut bits = SYNTH_FLAG | base.0;
        if bold {
            bits |= SYNTH_BOLD;
        }
        if italic {
            bits |= SYNTH_ITALIC;
        }
        FontId(bits)
    }

    fn real_index(&self, id: FontId) -> Option<usize> {
        if id.0 & SYNTH_FLAG != 0 {
            let base = (id.0 & SYNTH_BASE_MASK) as usize;
            if self.faces.get(base).is_some() {
                return Some(base);
            }
            return None;
        }
        let index = id.0 as usize;
        if self.faces.get(index).is_some() {
            Some(index)
        } else {
            None
        }
    }

    fn best(
        &self,
        family: Option<&str>,
        ch: Option<char>,
        weight: u16,
        style: FontStyle,
    ) -> Option<usize> {
        let mut best: Option<(usize, u16, u16, i32)> = None;
        for (index, metrics) in self.faces.iter().enumerate() {
            if let Some(family) = family {
                if !metrics.desc.family.eq_ignore_ascii_case(family) {
                    continue;
                }
            }
            if let Some(ch) = ch {
                if metrics.glyph(ch) == 0 {
                    continue;
                }
            }
            let rank = style_rank(metrics.desc.style, style);
            let distance = metrics.desc.weight.abs_diff(weight);
            let tie = if weight >= 500 {
                -(metrics.desc.weight as i32)
            } else {
                metrics.desc.weight as i32
            };
            let key = (rank, distance, tie);
            let replace = match best {
                Some((_, best_rank, best_distance, best_tie)) => {
                    key < (best_rank, best_distance, best_tie)
                }
                None => true,
            };
            if replace {
                best = Some((index, rank, distance, tie));
            }
        }
        best.map(|(index, _, _, _)| index)
    }

    fn face(&self, id: FontId) -> Option<FontRef<'_>> {
        let metrics = self.faces.get(self.real_index(id)?)?;
        Some(metrics.face.clone())
    }

    pub fn rasterize(&self, id: FontId, gid: u16, px: f32) -> Option<Arc<GlyphBitmap>> {
        self.rasterize_at(id, gid, px, 0.0, 0.0)
    }

    pub fn rasterize_at(
        &self,
        id: FontId,
        gid: u16,
        px: f32,
        dx: f32,
        dy: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        self.rasterize_at_stored(id, gid, px, dx, dy, None)
    }

    /// 同 [`Self::rasterize_at`]，但允许宿主持久化命中/回填。
    ///
    /// 键是稳定的：字体内容摘要 + 合成标志 + 字形号 + 量化后的字号/相位。
    /// 所以换进程、换会话、换书都能命中；字体文件或光栅器版本一变，键就变。
    /// 内核不做 I/O，`store` 由宿主实现（磁盘、IndexedDB……）。
    pub fn rasterize_at_stored(
        &self,
        id: FontId,
        gid: u16,
        px: f32,
        dx: f32,
        dy: f32,
        store: Option<&dyn Store>,
    ) -> Option<Arc<GlyphBitmap>> {
        if !px.is_finite() || px <= 0.0 || !dx.is_finite() || !dy.is_finite() {
            return None;
        }
        // 先只确认逻辑 id 有效，不解析 `Face`：命中缓存时不应再做一次字体解析。
        let index = self.real_index(id)?;
        // 相位量化：`dx`/`dy` 原样入键时，每个字形实例都是新条目（实测命中率
        // 13%）。亚像素位置只影响轮廓平移量，量化到 1/2 px 的几何误差 ≤0.25px，
        // 肉眼不可见，但同一字形的相位只剩 2 种（y 取整），缓存才装得下。
        let dx = (dx * 2.0).round() * 0.5;
        // 垂直相位直接归零：一行字共用一个基线，按行量化后仍是几十个取值，
        // 每个字形会被复制几十份；整数化后所有行共用一份，肉眼也看不出来。
        let dy = 0.0f32;
        let key = RasterKey::new(id, gid, px, dx, dy);
        if let Some(cached) = self.rasters.borrow().get(&key) {
            return cached.clone();
        }
        let disk_key = store.and_then(|_| self.disk_key(id, gid, px, dx));
        if let (Some(store), Some(disk_key)) = (store, disk_key) {
            let mut bytes = Vec::new();
            if store.get(disk_key, &mut bytes) {
                if let Some(bitmap) = glyph_from_bytes(&bytes) {
                    let bitmap = Arc::new(bitmap);
                    self.put_raster(key, Some(bitmap.clone()));
                    return Some(bitmap);
                }
            }
        }
        let result = self
            .rasterize_uncached(FontId(index as u16), id, gid, px, dx, dy)
            .map(Arc::new);
        if let (Some(store), Some(disk_key), Some(bitmap)) = (store, disk_key, result.as_deref()) {
            store.put(disk_key, &glyph_to_bytes(bitmap));
        }
        // `None` 也缓存：缺字、越界等失败结果同样会在翻页/缩放时重复询问。
        self.put_raster(key, result.clone());
        result
    }

    /// 写内存缓存，顺手维护字节数。淘汰是整体清空（见 `RASTER_CACHE_MAX`）。
    fn put_raster(&self, key: RasterKey, value: Option<Arc<GlyphBitmap>>) {
        let entry_bytes = value.as_deref().map(glyph_bytes).unwrap_or(0);
        let mut cache = self.rasters.borrow_mut();
        if cache.len() >= RASTER_CACHE_MAX
            || self.raster_bytes.get().saturating_add(entry_bytes) > RASTER_CACHE_BYTES
        {
            cache.clear();
            self.raster_bytes.set(0);
        }
        cache.insert(key, value);
        self.raster_bytes
            .set(self.raster_bytes.get().saturating_add(entry_bytes));
    }

    /// 持久化键。只有 base face 的内存摘要是稳定的：逻辑 id 里带着的
    /// 合成粗体/斜体标志也参与，因为那会改变位图本身（加粗多一圈、斜体切变）。
    fn disk_key(&self, id: FontId, gid: u16, px: f32, dx: f32) -> Option<u64> {
        let digest = self.faces.get(self.real_index(id)?)?.digest;
        let mut h = Fnv::new();
        h.u64(RASTER_FORMAT_VERSION);
        h.u64(digest);
        h.u16(id.0);
        h.u16(gid);
        h.u32(px.to_bits());
        h.u32(dx.to_bits());
        // `dy` 在 `rasterize_at_stored` 里已经归零，不进键。
        Some(ebook_ir::namespace(ebook_ir::NS_GLYPH, h.finish()))
    }

    /// 整个 `FontBook` 的身份：所有 face 摘要 + 描述的顺序敏感哈希。
    /// 排版缓存/持久化用它判断「字体集合有没有变」。
    pub fn fingerprint(&self) -> u64 {
        let mut h = Fnv::new();
        h.str("ebook-fontbook-v1");
        h.u32(self.faces.len() as u32);
        for metrics in &self.faces {
            h.u64(metrics.digest);
            h.str(&metrics.desc.family);
            h.u16(metrics.desc.weight);
            h.u8(metrics.desc.style as u8);
        }
        h.finish()
    }

    /// 字体内容摘要：只在 `parse` 时算一次（首尾各 64 字节 + 长度 + 描述），
    /// 不整份哈希几十 MB 的 CJK 字体。跨会话缓存只需要「不同字体不同键」，
    /// 同长度、同首尾的旧字体在现实中不会同时出现在一台设备上。
    pub fn face_digest(&self, id: FontId) -> Option<u64> {
        self.faces.get(self.real_index(id)?).map(|m| m.digest)
    }

    fn rasterize_uncached(
        &self,
        base: FontId,
        id: FontId,
        gid: u16,
        px: f32,
        dx: f32,
        dy: f32,
    ) -> Option<GlyphBitmap> {
        let face = self.face(base)?;
        let shear = if self.is_synthetic_italic(id) {
            SYNTH_SHEAR
        } else {
            0.0
        };
        let scale = px / face.head().ok()?.units_per_em() as f32;
        // 一遍解码同时得到包围盒（字体单位，含剪切）和设备空间折线。原来为了
        // 先知道位图尺寸，要把同一份轮廓解码、展平两遍。
        let mut flat = Flatten::new(shear, scale, dx, dy);
        draw_glyph(&face, gid, &mut flat)?;
        if !flat.any {
            return None;
        }
        let left_edge = (flat.min_x * scale + dx).floor();
        let right_edge = (flat.max_x * scale + dx).ceil();
        let top_edge = (flat.max_y * scale - dy).ceil();
        let bottom_edge = (flat.min_y * scale - dy).floor();
        let width = right_edge - left_edge;
        let height = top_edge - bottom_edge;
        if !(width >= 1.0 && height >= 1.0) {
            return None;
        }
        if width > u16::MAX as f32 || height > u16::MAX as f32 {
            return None;
        }
        let left = left_edge as i32;
        let top = -(top_edge as i32);
        if left < i16::MIN as i32
            || left > i16::MAX as i32
            || top < i16::MIN as i32
            || top > i16::MAX as i32
        {
            return None;
        }
        let w = width as usize;
        let h = height as usize;
        let mut rasterizer = raster::Coverage::new(w, h);
        // 设备坐标在展平时已经转成 1/256 定点；`left`/`top` 是整数像素，
        // 所以平移到原位只是减一个整数，不需要再走一次浮点。
        let ox = left_edge as i32 * raster::SUB;
        let oy = top_edge as i32 * raster::SUB;
        for seg in &flat.segs {
            rasterizer.draw_line((seg[0] - ox, oy - seg[1]), (seg[2] - ox, oy - seg[3]));
        }
        let mut alpha = vec![0u8; w * h];
        rasterizer.into_alpha(&mut alpha);
        let mut w = w;
        let mut left = left;
        if self.is_synthetic_bold(id) {
            let radius = 1usize;
            let padded_w = w + radius * 2;
            let mut padded = vec![0u8; padded_w * h];
            for y in 0..h {
                for x in 0..w {
                    let value = alpha[y * w + x];
                    if value == 0 {
                        continue;
                    }
                    let row = y * padded_w;
                    for shift in 0..=radius * 2 {
                        let target = &mut padded[row + x + shift];
                        if value > *target {
                            *target = value;
                        }
                    }
                }
            }
            alpha = padded;
            w = padded_w;
            left -= radius as i32;
        }
        Some(GlyphBitmap {
            w: w as u16,
            h: h as u16,
            left: left as i16,
            top: top as i16,
            alpha,
        })
    }
}

/// 读出与原实现相同的 ascender/descender：OS/2 显式要求 typo 度量时
/// 优先用它，否则用 hhea；hhea 为 0 时再退回 typo/win 度量。
fn line_metrics(font: &FontRef<'_>) -> Option<(f32, f32)> {
    let hhea = font.hhea().ok()?;
    let os2 = font.os2().ok();
    // 原实现只在 OS/2 version >= 4 时认 USE_TYPO_METRICS。
    let use_typo = os2.as_ref().is_some_and(|table| {
        table.version() >= 4
            && table
                .fs_selection()
                .contains(SelectionFlags::USE_TYPO_METRICS)
    });
    let ascent = if use_typo {
        os2.as_ref().map(|table| table.s_typo_ascender() as i32)
    } else {
        None
    }
    .unwrap_or_else(|| {
        let mut value = hhea.ascender().to_i16() as i32;
        if value == 0 {
            if let Some(os2) = &os2 {
                value = os2.s_typo_ascender() as i32;
                if value == 0 {
                    value = os2.us_win_ascent() as i16 as i32;
                }
            }
        }
        value
    });
    let descent = if use_typo {
        os2.as_ref().map(|table| table.s_typo_descender() as i32)
    } else {
        None
    }
    .unwrap_or_else(|| {
        let mut value = hhea.descender().to_i16() as i32;
        if value == 0 {
            if let Some(os2) = &os2 {
                value = os2.s_typo_descender() as i32;
                if value == 0 {
                    value = -(os2.us_win_descent() as i16 as i32);
                }
            }
        }
        value
    });
    Some((ascent as f32, descent as f32))
}

fn is_unicode_subtable(record: &EncodingRecord, subtable: &CmapSubtable<'_>) -> bool {
    const WINDOWS_UNICODE_BMP: u16 = 1;
    const WINDOWS_UNICODE_FULL: u16 = 10;
    match record.platform_id() {
        PlatformId::Unicode => true,
        PlatformId::Windows if record.encoding_id() == WINDOWS_UNICODE_BMP => true,
        PlatformId::Windows => {
            record.encoding_id() == WINDOWS_UNICODE_FULL
                && matches!(
                    subtable,
                    CmapSubtable::Format12(_) | CmapSubtable::Format13(_)
                )
        }
        _ => false,
    }
}

/// 收集 Unicode cmap 子表，按字节偏移去重（同一子表常被 Unicode 与 Windows
/// 两套记录同时引用）。保留记录顺序；与原来“任一子表映射到非 0 字形即可”
/// 的合并语义一致，只是不再把全部码位展开成排序表。
fn unicode_cmaps<'a>(font: &FontRef<'a>) -> Vec<CmapSubtable<'a>> {
    let mut cmaps: Vec<CmapSubtable<'a>> = Vec::new();
    let mut offsets: Vec<u32> = Vec::new();
    let Ok(table) = font.cmap() else {
        return cmaps;
    };
    for record in table.encoding_records() {
        let offset = record.subtable_offset().to_u32();
        if offsets.contains(&offset) {
            continue;
        }
        let Ok(subtable) = record.subtable(table.offset_data()) else {
            continue;
        };
        if !is_unicode_subtable(record, &subtable) {
            continue;
        }
        offsets.push(offset);
        cmaps.push(subtable);
    }
    cmaps
}

/// 把 `&mut dyn PathSink` 包成 Sized，避免 glyf/CFF 两条路径按 pen 类型
/// 单态化，wasm 体积只留一份。`dx` 用来抵消 read-fonts glyf 按左侧边距
/// 平移坐标的约定，恢复原来的“字形原点”坐标。
struct DynSink<'a> {
    inner: &'a mut dyn PathSink,
    dx: f32,
}

impl PathSink for DynSink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.inner.move_to(x + self.dx, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.inner.line_to(x + self.dx, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.inner.quad_to(cx0 + self.dx, cy0, x + self.dx, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.inner
            .curve_to(cx0 + self.dx, cy0, cx1 + self.dx, cy1, x + self.dx, y);
    }

    fn close(&mut self) {
        self.inner.close();
    }
}

/// 只给 glyf 轮廓用的最小上下文：不读 gvar/HVAR/OS2/hmtx，因此与原来的
/// 静态字体行为一致，也不把变体度量的代码拉进来。
struct StaticOutline<'a> {
    glyf: Glyf<'a>,
    loca: Loca<'a>,
    units_per_em: u16,
}

impl<'a> OutlineContext<'a> for StaticOutline<'a> {
    fn glyph(&self, glyph: GlyphId) -> Option<LocaGlyph<'a>> {
        self.loca.get(glyph, &self.glyf)
    }

    fn glyph_variation_data(&self, _glyph: GlyphId) -> Option<GlyphVariationData<'a>> {
        None
    }

    fn has_gvar(&self) -> bool {
        false
    }

    fn phantom_point_deltas(
        &self,
        _glyph: GlyphId,
    ) -> Option<[FontPoint<Fixed>; read_fonts::tables::glyf::PHANTOM_POINT_COUNT]> {
        None
    }

    fn units_per_em(&self) -> u16 {
        self.units_per_em
    }

    fn h_metrics(&self, _glyph: GlyphId) -> (i32, i32) {
        (0, 0)
    }

    fn h_line_metrics(&self) -> (i32, i32) {
        (0, 0)
    }
}

/// 按原实现的来源顺序取轮廓：先 glyf，再 CFF；不启用 CFF2/VARC。
/// 首点为二次离曲线点时从第二个点/首尾中点起步（ScanForward）。
fn draw_glyph(font: &FontRef<'_>, gid: u16, sink: &mut dyn PathSink) -> Option<()> {
    let glyph = GlyphId::new(gid as u32);
    let mut sink = DynSink {
        inner: sink,
        dx: 0.0,
    };
    if let (Ok(glyf), Ok(loca)) = (font.glyf(), font.loca(None)) {
        let context = StaticOutline {
            glyf,
            loca,
            units_per_em: font.head().ok()?.units_per_em(),
        };
        let mut outline = Outline::<ScaleF32>::new();
        let loaded = outline.load(&context, glyph, None).ok()?;
        // read-fonts 的 OutlineRef 已经按左侧边距平移；加回去得到字形原点坐标。
        sink.dx = loaded.phantom_points()[0].x;
        return loaded
            .to_path(PathContourStart::ScanForward, &mut sink)
            .then_some(());
    }
    let cff = CffFontRef::new_cff(
        font.cff().ok()?.offset_data().as_bytes(),
        0,
        Some(font.head().ok()?.units_per_em() as i32),
    )
    .ok()?;
    let coords: &[F2Dot14] = &[];
    let subfont = cff.subfont(cff.subfont_index(glyph)?, coords).ok()?;
    cff.draw(&subfont, glyph, coords, None, &mut sink).ok()?;
    Some(())
}

fn style_rank(found: FontStyle, wanted: FontStyle) -> u16 {
    if found == wanted {
        return 0;
    }
    match wanted {
        FontStyle::Normal => match found {
            FontStyle::Oblique => 1,
            FontStyle::Italic => 2,
            FontStyle::Normal => 0,
        },
        FontStyle::Italic => match found {
            FontStyle::Oblique => 1,
            FontStyle::Normal => 2,
            FontStyle::Italic => 0,
        },
        FontStyle::Oblique => match found {
            FontStyle::Italic => 1,
            FontStyle::Normal => 2,
            FontStyle::Oblique => 0,
        },
    }
}

/// 一次轮廓遍历同时产出：字体单位包围盒（含剪切，用于定位位图）和设备空间
/// 折线段（相对原点，画的时候再平移到 `left`/`top`）。
///
/// 展平在设备空间做：细分步数按映射后的弦高误差算，和原来一样。
struct Flatten {
    shear: f32,
    scale: f32,
    dx: f32,
    dy: f32,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    any: bool,
    /// 设备空间折线，1/256 定点、未平移（原点在字形原点）。
    segs: Vec<[i32; 4]>,
    start: (f32, f32),
    current: (f32, f32),
    current_fix: (i32, i32),
}

impl Flatten {
    fn new(shear: f32, scale: f32, dx: f32, dy: f32) -> Self {
        Self {
            shear,
            scale,
            dx,
            dy,
            min_x: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            min_y: f32::INFINITY,
            max_y: f32::NEG_INFINITY,
            any: false,
            segs: Vec::new(),
            start: (0.0, 0.0),
            current: (0.0, 0.0),
            current_fix: (0, 0),
        }
    }

    fn add(&mut self, x: f32, y: f32) {
        let x = x + self.shear * y;
        self.min_x = self.min_x.min(x);
        self.max_x = self.max_x.max(x);
        self.min_y = self.min_y.min(y);
        self.max_y = self.max_y.max(y);
        self.any = true;
    }

    /// 映射到设备空间：原点在字形原点，y 向上（画的时候取 `top - y`）。
    fn map(&self, x: f32, y: f32) -> (f32, f32) {
        (
            (x + self.shear * y) * self.scale + self.dx,
            y * self.scale - self.dy,
        )
    }

    fn line_to_point(&mut self, p: (f32, f32)) {
        let from = self.current_fix;
        let to = (raster::to_fixed(p.0), raster::to_fixed(p.1));
        self.segs.push([from.0, from.1, to.0, to.1]);
        self.current = p;
        self.current_fix = to;
    }
}

impl PathSink for Flatten {
    fn move_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
        let p = self.map(x, y);
        self.start = p;
        self.current = p;
        self.current_fix = (raster::to_fixed(p.0), raster::to_fixed(p.1));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
        let p = self.map(x, y);
        self.line_to_point(p);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.add(x1, y1);
        self.add(x, y);
        let start = self.current;
        let control = self.map(x1, y1);
        let end = self.map(x, y);
        // 在设备空间自己细分，而不是交给栅格器的固定容差：通用光栅器的四边形
        // 细分只有 3 段起步，24px 的圆环会因此少约 2% 的墨。
        let excess = distance(start, control) + distance(control, end) - distance(start, end);
        let steps = curve_steps(excess);
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let p = quad_at(start, control, end, t);
            self.line_to_point(p);
        }
        self.current = end;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.add(x1, y1);
        self.add(x2, y2);
        self.add(x, y);
        let start = self.current;
        let control1 = self.map(x1, y1);
        let control2 = self.map(x2, y2);
        let end = self.map(x, y);
        let excess =
            distance(start, control1) + distance(control1, control2) + distance(control2, end)
                - distance(start, end);
        let steps = curve_steps(excess);
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let p = cubic_at(start, control1, control2, end, t);
            self.line_to_point(p);
        }
        self.current = end;
    }

    fn close(&mut self) {
        let start = self.start;
        self.line_to_point(start);
    }
}

fn distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    (dx * dx + dy * dy).sqrt()
}

/// 按弦高误差选折线段数：四边形在参数 1/2 处离弦最远，约为控制多边形
/// 超出量的四分之一；取 0.01 像素的目标误差，再夹到 [1, 64]。
///
/// 系数 200 实际对应约 1/800 像素的弦高误差，是可以调的：改成 25（约 0.01
/// 像素）能把 19px 汉字的折线段从 99 条降到 66 条、冷绘快 20%，但个别尖锐
/// 笔画会挪动约 0.2 像素——不是纯收益，所以保持现状。
fn curve_steps(excess: f32) -> usize {
    // `!` 与 `<=` 对 NaN 的判定不同：这里把 NaN 也当作“没有超出量”，
    // 与原来的 `!(excess > 0.0)` 完全等价。
    if excess.is_nan() || excess <= 0.0 {
        return 1;
    }
    let steps = (excess * 200.0).sqrt().ceil() as usize;
    steps.clamp(1, 64)
}

fn quad_at(a: (f32, f32), b: (f32, f32), c: (f32, f32), t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    (
        u * u * a.0 + 2.0 * u * t * b.0 + t * t * c.0,
        u * u * a.1 + 2.0 * u * t * b.1 + t * t * c.1,
    )
}

fn cubic_at(a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32), t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    (
        u * u * u * a.0 + 3.0 * u * u * t * b.0 + 3.0 * u * t * t * c.0 + t * t * t * d.0,
        u * u * u * a.1 + 3.0 * u * u * t * b.1 + 3.0 * u * t * t * c.1 + t * t * t * d.1,
    )
}

/// 从文本本身猜语言：只用于 `locl` 之类的替换，猜不到就算了。
///
/// 优先看假名/谚文（日/韩必须区分），再看汉字（默认按中文），最后拉丁字母按英文。
fn guess_language(text: &str) -> Option<&'static str> {
    let mut han = false;
    let mut latin = false;
    for ch in text.chars().take(64) {
        match ch as u32 {
            0x3040..=0x30FF | 0x31F0..=0x31FF => return Some("ja"),
            0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F => return Some("ko"),
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => han = true,
            _ => {
                if ch.is_ascii_alphabetic() {
                    latin = true;
                }
            }
        }
    }
    if han {
        Some("zh")
    } else if latin {
        Some("en")
    } else {
        None
    }
}

const RASTER_FORMAT_VERSION: u64 = 2;

/// 字形位图的持久化编码：`w u16 | h u16 | left i16 | top i16 | alpha[w*h]`。
/// 小端、无对齐要求，逐字节可复现。
fn glyph_to_bytes(bitmap: &GlyphBitmap) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + bitmap.alpha.len());
    out.extend_from_slice(&bitmap.w.to_le_bytes());
    out.extend_from_slice(&bitmap.h.to_le_bytes());
    out.extend_from_slice(&bitmap.left.to_le_bytes());
    out.extend_from_slice(&bitmap.top.to_le_bytes());
    out.extend_from_slice(&bitmap.alpha);
    out
}

/// 解码并校验：长度必须严格等于 `w*h + 8`，否则当作未命中。
fn glyph_from_bytes(bytes: &[u8]) -> Option<GlyphBitmap> {
    if bytes.len() < 8 {
        return None;
    }
    let w = u16::from_le_bytes([bytes[0], bytes[1]]);
    let h = u16::from_le_bytes([bytes[2], bytes[3]]);
    let left = i16::from_le_bytes([bytes[4], bytes[5]]);
    let top = i16::from_le_bytes([bytes[6], bytes[7]]);
    let len = w as usize * h as usize;
    if bytes.len() != 8 + len {
        return None;
    }
    Some(GlyphBitmap {
        w,
        h,
        left,
        top,
        alpha: bytes[8..].to_vec(),
    })
}

/// 字体内容摘要。见 `FontBook::disk_key` 的说明。
fn face_digest(desc: &FontDesc, bytes: &[u8]) -> u64 {
    let mut h = Fnv::new();
    h.str("ebook-face-v1");
    h.str(&desc.family);
    h.u16(desc.weight);
    h.u8(desc.style as u8);
    h.u32(bytes.len() as u32);
    let head = bytes.len().min(64);
    h.bytes(&bytes[..head]);
    let tail = bytes.len().saturating_sub(64).max(head);
    h.bytes(&bytes[tail..]);
    h.finish()
}

/// 极简 FNV-1a：只用于缓存键，不用于安全用途。
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn u8(&mut self, value: u8) {
        self.0 ^= value as u64;
        self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
    }

    fn u16(&mut self, value: u16) {
        for byte in value.to_le_bytes() {
            self.u8(byte);
        }
    }

    fn u32(&mut self, value: u32) {
        for byte in value.to_le_bytes() {
            self.u8(byte);
        }
    }

    fn u64(&mut self, value: u64) {
        for byte in value.to_le_bytes() {
            self.u8(byte);
        }
    }

    fn bytes(&mut self, value: &[u8]) {
        for &byte in value {
            self.u8(byte);
        }
    }

    fn str(&mut self, value: &str) {
        self.bytes(value.as_bytes());
        self.u8(0xff);
    }

    fn finish(self) -> u64 {
        self.0
    }
}

fn glyph_bytes(bitmap: &GlyphBitmap) -> usize {
    core::mem::size_of::<GlyphBitmap>().saturating_add(bitmap.w as usize * bitmap.h as usize)
}

fn shape_bytes(key: &ShapeKey, glyphs: &[ShapeGlyph]) -> usize {
    core::mem::size_of::<ShapeKey>()
        .saturating_add(key.text.len())
        .saturating_add(key.lang.as_ref().map_or(0, String::len))
        .saturating_add(
            glyphs
                .len()
                .saturating_mul(core::mem::size_of::<ShapeGlyph>()),
        )
}

impl TextMeasurer for FontBook {
    /// 用 harfrust（HarfBuzz 的 Rust 移植）整形：kerning、ligature 默认开，
    /// script/language 从入参或文本猜。
    ///
    /// 返回的字形按**逻辑顺序**（RTL run 内部会翻回去），`ch` 是簇首字符在
    /// `text` 里的字节偏移，和逐字实现保持同一套语义。
    fn shape(&self, text: &str, font: FontId, size: f32, out: &mut Vec<ShapeGlyph>) -> f32 {
        let Some(metrics) = self
            .real_index(font)
            .and_then(|index| self.faces.get(index))
        else {
            return shape_per_char(self, text, font, size, out);
        };
        if !size.is_finite() || size <= 0.0 {
            return 0.0;
        }
        // 键包含字体、字号、文本和当前注入的语言。语言同时影响 `locl`，
        // 文本本身又决定脚本/猜出来的语言，所以命中即可直接复用整段结果。
        let key = ShapeKey::new(font, size, text, self.lang.as_deref());
        if let Some((total, glyphs)) = self.shapes.borrow().get(&key) {
            out.extend_from_slice(glyphs);
            return *total;
        }
        // harfrust 的 `Font` 是 read-fonts 的 owning font，不按 px 建面，
        // 整形永远以 units-per-em 输出，下面统一乘 `size / upem`。
        let Some(hb_font) = metrics.hb_font.as_ref() else {
            return shape_per_char(self, text, font, size, out);
        };
        self.shape_calls.set(self.shape_calls.get() + 1);
        self.shape_input_bytes
            .set(self.shape_input_bytes.get() + text.len() as u64);
        let shaper = harfrust::ShaperFont::new(hb_font);
        let mut buffer = self.shape_buffer.borrow_mut();
        buffer.clear();
        buffer.push_str(text);
        // 语言优先级：宿主注入 > 文本猜。脚本交给 guess，猜不到就是 Zyyy。
        if let Some(lang) = self.lang.as_deref().or_else(|| guess_language(text)) {
            if let Ok(lang) = lang.parse::<harfrust::Language>() {
                buffer.set_language(Some(lang));
            }
        }
        buffer.guess_segment_properties();
        let direction = buffer.direction();
        let script = buffer.script();
        let language = buffer.language().cloned();
        let rtl = direction == harfrust::Direction::RightToLeft;
        // 编译一次整形计划，之后同 (字体, 方向, 脚本, 语言) 的 run 直接复用。
        // 没有这一层时，每条 run 都要重扫一遍 GSUB/GPOS 特性表。
        let plan_key = (font.0, direction, script, language.clone());
        let mut plans = self.plans.0.borrow_mut();
        let plan = plans.entry(plan_key).or_insert_with(|| {
            harfrust::ShapePlan::new(hb_font, direction, script, language.as_ref(), &[])
        });
        if harfrust::shape(
            &shaper,
            &mut buffer,
            harfrust::ShapeOptions::new().plan(Some(plan)),
        )
        .is_err()
        {
            return shape_per_char(self, text, font, size, out);
        }
        drop(plans);
        let scale = size / metrics.units_per_em;
        let mut total = 0.0f32;
        let mut glyphs: Vec<ShapeGlyph> = Vec::with_capacity(buffer.len());
        for (info, position) in buffer
            .glyph_infos()
            .iter()
            .zip(buffer.glyph_positions().iter())
        {
            let dx = position.x_advance as f32 * scale;
            let dy = position.y_offset as f32 * scale;
            total += dx;
            glyphs.push(ShapeGlyph {
                gid: info.glyph_id.min(u16::MAX as u32) as u16,
                dx,
                dy,
                ch: info.cluster,
            });
        }
        if rtl {
            // HarfBuzz 对 RTL 输出的是视觉顺序；IR 要逻辑顺序。
            glyphs.reverse();
        }
        out.extend_from_slice(&glyphs);
        let entry_bytes = shape_bytes(&key, &glyphs);
        let mut cache = self.shapes.borrow_mut();
        if cache.len() >= SHAPE_CACHE_MAX
            || self.shape_bytes.get().saturating_add(entry_bytes) > SHAPE_CACHE_BYTES
        {
            cache.clear();
            self.shape_bytes.set(0);
        }
        cache.insert(key, (total, glyphs));
        self.shape_bytes
            .set(self.shape_bytes.get().saturating_add(entry_bytes));
        total
    }

    fn advance(&self, ch: char, font: FontId, size: f32) -> f32 {
        match self
            .real_index(font)
            .and_then(|index| self.faces.get(index))
        {
            Some(metrics) => metrics.advance(ch) * size,
            None => 0.0,
        }
    }

    fn ascent(&self, font: FontId, size: f32) -> f32 {
        match self
            .real_index(font)
            .and_then(|index| self.faces.get(index))
        {
            Some(metrics) => metrics.ascender / metrics.units_per_em * size,
            None => size * 0.8,
        }
    }

    fn descent(&self, font: FontId, size: f32) -> f32 {
        match self
            .real_index(font)
            .and_then(|index| self.faces.get(index))
        {
            Some(metrics) => metrics.descender.abs() / metrics.units_per_em * size,
            None => size * 0.2,
        }
    }

    fn covers(&self, ch: char, font: FontId) -> bool {
        self.real_index(font)
            .and_then(|index| self.faces.get(index))
            .map(|metrics| metrics.glyph(ch) != 0)
            .unwrap_or(false)
    }

    fn glyph_id(&self, ch: char, font: FontId) -> u16 {
        self.real_index(font)
            .and_then(|index| self.faces.get(index))
            .map(|metrics| metrics.glyph(ch))
            .unwrap_or(0)
    }

    fn select(&self, spec: &FontSpec) -> FontId {
        FontBook::select(self, spec)
    }

    fn select_char(&self, spec: &FontSpec, ch: char) -> FontId {
        FontBook::select_char(self, spec, ch)
    }

    /// 宿主加载了字体，就已经明确接受“排版要用真实字体”：断字词典也在这里注入。
    /// 没装任何字体时 `layout` 走 `StubMeasurer`，`hyphens: auto` 不生效。
    /// 英文词典本身还受 `hyphen-en` feature 控制，默认不链入 `en.pat`。
    fn hyphenator(&self) -> Option<&dyn Hyphenator> {
        #[cfg(feature = "hyphen-en")]
        {
            Some(&self.english)
        }
        #[cfg(not(feature = "hyphen-en"))]
        {
            None
        }
    }
}

impl Resources for FontBook {
    fn glyph_alpha(&mut self, font: FontId, gid: u16, px: f32) -> Option<Arc<GlyphBitmap>> {
        self.rasterize(font, gid, px)
    }

    fn glyph_alpha_at(
        &mut self,
        font: FontId,
        gid: u16,
        px: f32,
        dx: f32,
        dy: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        self.rasterize_at(font, gid, px, dx, dy)
    }

    fn image(&mut self, _id: ImageId, _target: ebook_ir::SizeF) -> Option<Arc<ImageData>> {
        None
    }
}
