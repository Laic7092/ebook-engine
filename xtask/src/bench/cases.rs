//! 基准用例：三层（micro / meso / macro）。
//!
//! 每个用例声明自己的**工作量单位**（字形、像素、字节、页），这样数字既能
//! 横向比较（ns/glyph），也能在换机器后通过归一化保持可比。
//!
//! 命名约定：`<层>/<场景>/<阶段>`。同一场景里的阶段共享一个 `group`，输出时
//! 会给出它占该场景 `total` 的百分比——这就是“成本分布”。

use std::collections::HashMap;
use std::hint::black_box;
use std::sync::{Arc, Mutex};

use ebook_font::FontBook;
use ebook_format::epub::EpubReader;
use ebook_format::image::{decode_image, decode_image_scaled, image_size};
use ebook_format::MemorySource;
use ebook_ir::perf::Phase;
use ebook_ir::{
    codec, EdgesF, Fit, GlyphBitmap, ImageData, ImageId, LayoutResult, RectF, Resources, Rgba8,
    SizeF, Surface,
};
use ebook_layout::{Layout, LayoutEnv, NoImageSizes, PageConstraint, ResourceView, TextMeasurer};
use ebook_raster::RgbaSurface;
use ebook_reader::{Engine, FlowPos, Style, Viewport};

use super::stats::Summary;
use super::{measure, measure_phases, measure_with_setup, peak_bytes, Cfg};

/// 只存在于 bench 进程里的持久化存储：模拟宿主的磁盘/IndexedDB。
///
/// 用 `Mutex` 而不是 `RefCell`：`Store` 要求 `Send + Sync`，宿主侧
/// （iOS 的磁盘缓存、浏览器的 IndexedDB）本来也都是线程安全的句柄。
#[derive(Default)]
struct BenchStore {
    map: Mutex<HashMap<u64, Vec<u8>>>,
}

impl ebook_ir::Store for BenchStore {
    fn get(&self, key: u64, out: &mut Vec<u8>) -> bool {
        let map = self.map.lock().unwrap();
        match map.get(&key) {
            Some(bytes) => {
                out.clear();
                out.extend_from_slice(bytes);
                true
            }
            None => false,
        }
    }

    fn put(&self, key: u64, value: &[u8]) {
        self.map.lock().unwrap().insert(key, value.to_vec());
    }
}

#[derive(Debug)]
pub struct Outcome {
    pub name: String,
    pub group: String,
    pub total: bool,
    pub unit: &'static str,
    pub units: f64,
    pub summary: Summary,
    pub bytes: Option<u64>,
    pub counters: Vec<(&'static str, String)>,
}

pub fn collect() -> Result<Vec<Outcome>, String> {
    let mut out = Vec::new();
    meso_en(&mut out)?;
    meso_zh(&mut out)?;
    meso_images(&mut out)?;
    micro_font(&mut out)?;
    micro_codec(&mut out)?;
    micro_image(&mut out)?;
    macro_engine(&mut out)?;
    macro_zh(&mut out)?;
    Ok(out)
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{path}: {e}"))
}

fn add(out: &mut Vec<Outcome>, o: Outcome) {
    out.push(o);
}

fn push(
    out: &mut Vec<Outcome>,
    name: &str,
    group: &str,
    total: bool,
    unit: &'static str,
    units: f64,
    summary: Summary,
) {
    add(
        out,
        Outcome {
            name: String::from(name),
            group: String::from(group),
            total,
            unit,
            units,
            summary,
            bytes: None,
            counters: Vec::new(),
        },
    );
}

/// 把阶段读数扩成一组用例：各阶段 + `other`（没归因的）+ `total`。
///
/// 阶段是含嵌套的原始值，调用方传进来前先做减法；`other` 用 total 减各阶段，
/// 保证 share 一列能加起来接近 100%。
fn add_phases(
    out: &mut Vec<Outcome>,
    prefix: &str,
    group: &str,
    total: Summary,
    phases: &[(&str, Summary)],
    unit: &'static str,
    units: f64,
) {
    let mut covered = 0u64;
    for (label, summary) in phases {
        covered = covered.saturating_add(summary.p50);
        out.push(Outcome {
            name: format!("{prefix}/{label}"),
            group: String::from(group),
            total: false,
            unit,
            units,
            summary: *summary,
            bytes: None,
            counters: Vec::new(),
        });
    }
    let other = total.p50.saturating_sub(covered);
    if other > 0 {
        let summary = Summary {
            p50: other,
            p90: other,
            max: other,
            cv: 0.0,
            calib: total.calib,
        };
        out.push(Outcome {
            name: format!("{prefix}/other"),
            group: String::from(group),
            total: false,
            unit,
            units,
            summary,
            bytes: None,
            counters: Vec::new(),
        });
    }
    out.push(Outcome {
        name: format!("{prefix}/total"),
        group: String::from(group),
        total: true,
        unit,
        units,
        summary: total,
        bytes: None,
        counters: Vec::new(),
    });
}

// ---------------------------------------------------------------------------
// meso：真实 EPUB 的整条流水线
// ---------------------------------------------------------------------------

const LIGHT: Cfg = Cfg {
    iters: 21,
    warmup: 3,
    reps: 1,
};
const HEAVY: Cfg = Cfg {
    iters: 9,
    warmup: 2,
    reps: 1,
};
const TOTAL: Cfg = Cfg {
    iters: 9,
    warmup: 2,
    reps: 1,
};

fn constraint() -> PageConstraint {
    PageConstraint::new(600.0, 800.0).with_margin(EdgesF::all(24.0))
}

/// 光栅后端：字形来自 FontBook（命中缓存时只查表）。
struct FontsOnly<'a> {
    fonts: &'a FontBook,
}

impl Resources for FontsOnly<'_> {
    fn glyph_alpha(
        &mut self,
        font: ebook_ir::FontId,
        gid: u16,
        px: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        self.fonts.rasterize(font, gid, px)
    }

    fn glyph_alpha_at(
        &mut self,
        font: ebook_ir::FontId,
        gid: u16,
        px: f32,
        dx: f32,
        dy: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        self.fonts.rasterize_at(font, gid, px, dx, dy)
    }

    fn image(&mut self, _id: ImageId, _target: SizeF) -> Option<Arc<ImageData>> {
        None
    }
}

fn meso_doc(
    out: &mut Vec<Outcome>,
    group: &str,
    book: &str,
    font: &str,
    chapter: usize,
) -> Result<(), String> {
    let epub = read(book)?;
    let font_bytes = read(font)?;
    let mut src = MemorySource::new();
    src.insert(book, epub.clone());
    let opened = ebook_format::open(&src).map_err(|e| format!("{book}: {e:?}"))?;
    let doc = opened
        .chapter(&src, chapter)
        .map_err(|e| format!("{book} chapter: {e:?}"))?;
    let mut fonts = FontBook::new();
    let fid = fonts
        .add(font_bytes.clone())
        .ok_or_else(|| format!("{font}: parse failed"))?;
    let c = constraint();
    let ir = {
        let env = LayoutEnv {
            measurer: &fonts,
            resources: &NoImageSizes,
        };
        Layout::new().layout(&doc, &env, &c)
    };
    let stats = ir.stats_with_doc(&doc);
    let encoded = codec::to_bytes(&ir).map_err(|e| format!("encode: {e:?}"))?;
    let page = ir.page(0).ok_or_else(|| format!("{book}: no page"))?;
    let mut surface = RgbaSurface::from_page(page);
    let pixels = (surface.width() * surface.height()) as f64;

    let kb = epub.len() as f64 / 1024.0;
    let text_bytes = doc.text.len() as f64;
    let font_kb = font_bytes.len() as f64 / 1024.0;
    let glyphs = stats.glyphs as f64;
    let ir_bytes = encoded.len() as f64;

    push(
        out,
        &format!("{group}/open"),
        group,
        false,
        "KB",
        kb,
        measure(LIGHT, || {
            black_box(ebook_format::open(&src).expect("open"));
        }),
    );
    push(
        out,
        &format!("{group}/chapter"),
        group,
        false,
        "KB text",
        text_bytes / 1024.0,
        measure(LIGHT, || {
            black_box(opened.chapter(&src, 0).expect("chapter"));
        }),
    );
    push(
        out,
        &format!("{group}/font"),
        group,
        false,
        "KB",
        font_kb,
        measure(LIGHT, || {
            let mut f = FontBook::new();
            let id = f.add(font_bytes.clone()).expect("font");
            black_box((f.len(), id));
        }),
    );
    let (layout_phases, layout_total) = measure_phases(LIGHT, || {
        let env = LayoutEnv {
            measurer: &fonts,
            resources: &NoImageSizes,
        };
        black_box(Layout::new().layout(&doc, &env, &c));
    });
    push(
        out,
        &format!("{group}/layout"),
        group,
        false,
        "glyph",
        glyphs,
        layout_total,
    );
    // `flow` 含 `shape`，展示时减掉，剩下的才是断行/块布局。
    let shape = layout_phases[Phase::Shape.index()];
    let mut flow_exclusive = layout_phases[Phase::Flow.index()];
    flow_exclusive.p50 = flow_exclusive.p50.saturating_sub(shape.p50);
    flow_exclusive.p90 = flow_exclusive.p90.saturating_sub(shape.p90);
    flow_exclusive.max = flow_exclusive.max.saturating_sub(shape.max);
    add_phases(
        out,
        &format!("{group}/layout"),
        &format!("{group}/layout"),
        layout_total,
        &[
            ("flow", flow_exclusive),
            ("shape", layout_phases[Phase::Shape.index()]),
            ("units", layout_phases[Phase::Units.index()]),
            ("paginate", layout_phases[Phase::Paginate.index()]),
            ("assemble", layout_phases[Phase::Assemble.index()]),
        ],
        "glyph",
        glyphs,
    );
    push(
        out,
        &format!("{group}/layout-cold"),
        group,
        false,
        "glyph",
        glyphs,
        measure(LIGHT, || {
            fonts.clear_caches();
            let env = LayoutEnv {
                measurer: &fonts,
                resources: &NoImageSizes,
            };
            black_box(Layout::new().layout(&doc, &env, &c));
        }),
    );
    push(
        out,
        &format!("{group}/encode"),
        group,
        false,
        "KB IR",
        ir_bytes / 1024.0,
        measure(LIGHT, || {
            black_box(codec::to_bytes(&ir).expect("encode"));
        }),
    );
    push(
        out,
        &format!("{group}/decode"),
        group,
        false,
        "KB IR",
        ir_bytes / 1024.0,
        measure(LIGHT, || {
            black_box(codec::decode::<LayoutResult>(&encoded).expect("decode"));
        }),
    );
    {
        let mut res = FontsOnly { fonts: &fonts };
        push(
            out,
            &format!("{group}/paint"),
            group,
            false,
            "px",
            pixels,
            measure(LIGHT, || {
                surface.render_page(&ir, 0, &mut res).expect("paint");
                black_box(surface.pixel(0, 0));
            }),
        );
    }
    {
        let mut res = FontsOnly { fonts: &fonts };
        let (paint_phases, paint_total) = measure_phases(LIGHT, || {
            fonts.clear_caches();
            surface.render_page(&ir, 0, &mut res).expect("paint");
            black_box(surface.pixel(0, 0));
        });
        push(
            out,
            &format!("{group}/paint-cold"),
            group,
            false,
            "px",
            pixels,
            paint_total,
        );
        add_phases(
            out,
            &format!("{group}/paint-cold"),
            &format!("{group}/paint-cold"),
            paint_total,
            &[
                ("glyph", paint_phases[Phase::Glyph.index()]),
                ("rect", paint_phases[Phase::Rect.index()]),
                ("image", paint_phases[Phase::Image.index()]),
            ],
            "px",
            pixels,
        );
    }

    let mut run_total = || {
        let mut src = MemorySource::new();
        src.insert("en.epub", epub.clone());
        let opened = ebook_format::open(&src).expect("open");
        let doc = opened.chapter(&src, 0).expect("chapter");
        let mut fonts = FontBook::new();
        fonts.add(font_bytes.clone()).expect("font");
        let env = LayoutEnv {
            measurer: &fonts,
            resources: &NoImageSizes,
        };
        let ir = Layout::new().layout(&doc, &env, &c);
        let encoded = codec::to_bytes(&ir).expect("encode");
        let page = ir.page(0).expect("page");
        let mut surface = RgbaSurface::from_page(page);
        let mut res = FontsOnly { fonts: &fonts };
        surface.render_page(&ir, 0, &mut res).expect("paint");
        black_box((encoded.len(), surface.pixel(0, 0)));
    };
    let alloc = super::alloc_stats(&mut run_total);
    let mut total = Outcome {
        name: format!("{group}/total"),
        group: String::from(group),
        total: true,
        unit: "page",
        units: 1.0,
        summary: measure(TOTAL, &mut run_total),
        bytes: Some(alloc.peak),
        counters: vec![
            ("nodes", stats.nodes.to_string()),
            ("lines", stats.lines.to_string()),
            ("glyphs", stats.glyphs.to_string()),
            ("chars", doc.text.chars().count().to_string()),
            (
                "distinct",
                doc.text
                    .chars()
                    .filter(|ch| !ch.is_whitespace())
                    .map(|ch| TextMeasurer::glyph_id(&fonts, ch, fid))
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    .to_string(),
            ),
            ("ops", stats.ops.to_string()),
            ("ir_bytes", encoded.len().to_string()),
            ("layout_bytes", stats.layout_bytes.to_string()),
            ("allocs", alloc.allocs.to_string()),
            ("alloc_bytes", alloc.bytes.to_string()),
        ],
    };
    total.counters.push(("pages", stats.pages.to_string()));
    add(out, total);
    Ok(())
}

/// 英文书的整条流水线。
fn meso_en(out: &mut Vec<Outcome>) -> Result<(), String> {
    meso_doc(
        out,
        "meso/en",
        "fixtures/en.epub",
        "fixtures/font/test.ttf",
        0,
    )
}

/// 中文书的整条流水线。
///
/// 第 1 章是散文（真实用字分布）；`zh-novel.epub` 其余 7 章是稠密语料，
/// 一页几乎没有重复字形，那是中文冷光栅的上界，需要时单独取一章看。
fn meso_zh(out: &mut Vec<Outcome>) -> Result<(), String> {
    if !std::path::Path::new("fixtures/font/zh.ttf").exists() {
        return Err(String::from(
            "中文夹具缺失：跑 scripts/generate.sh（需要 fonttools 或 ZH_FONT_SRC）",
        ));
    }
    meso_doc(
        out,
        "meso/zh",
        "fixtures/zh-novel.epub",
        "fixtures/font/zh.ttf",
        0,
    )?;
    meso_zh_dense(out)
}

/// 稠密章：一页几乎没有重复字形（真实小说一页约 250 个不同字，这里 600 多）。
///
/// 只量冷首屏。它和 `meso/zh` 的差就是“用字分散度”这一项的影响，中文冷启动
/// 的上界在这里看得见——不用等一本真的诗集来暴露。
fn meso_zh_dense(out: &mut Vec<Outcome>) -> Result<(), String> {
    let epub = read("fixtures/zh-novel.epub")?;
    let font_bytes = read("fixtures/font/zh.ttf")?;
    let mut src = MemorySource::new();
    src.insert("zh-novel.epub", epub);
    let opened = ebook_format::open(&src).map_err(|e| format!("zh-novel.epub: {e:?}"))?;
    let doc = opened
        .chapter(&src, 1)
        .map_err(|e| format!("zh-novel.epub chapter 1: {e:?}"))?;
    let mut fonts = FontBook::new();
    let fid = fonts
        .add(font_bytes)
        .ok_or_else(|| String::from("fixtures/font/zh.ttf: parse failed"))?;
    let ir = {
        let env = LayoutEnv {
            measurer: &fonts,
            resources: &NoImageSizes,
        };
        Layout::new().layout(&doc, &env, &constraint())
    };
    let page = ir
        .page(0)
        .ok_or_else(|| String::from("zh-novel.epub: no page"))?;
    let mut surface = RgbaSurface::from_page(page);
    let pixels = (surface.width() * surface.height()) as f64;
    let mut res = FontsOnly { fonts: &fonts };
    push(
        out,
        "meso/zh/dense/paint-cold",
        "meso/zh/dense",
        false,
        "px",
        pixels,
        measure(LIGHT, || {
            fonts.clear_caches();
            surface.render_page(&ir, 0, &mut res).expect("paint");
            black_box(surface.pixel(0, 0));
        }),
    );
    out.last_mut().expect("dense").counters.push((
        "distinct",
        doc.text
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .map(|ch| TextMeasurer::glyph_id(&fonts, ch, fid))
            .collect::<std::collections::HashSet<_>>()
            .len()
            .to_string(),
    ));
    Ok(())
}

/// 尺寸表：排版只问固有尺寸，不解码像素。
struct Sizes(Vec<Option<SizeF>>);

impl ResourceView for Sizes {
    fn image_size(&self, id: ImageId) -> Option<SizeF> {
        self.0.get(id as usize).copied().flatten()
    }
}

/// 光栅资源：字形走 FontBook，图片按目标尺寸解码并缓存（和真宿主一样）。
struct Media<'a> {
    reader: &'a EpubReader<'a>,
    srcs: Vec<Option<String>>,
    cache: Vec<Option<Arc<ImageData>>>,
}

impl Media<'_> {
    fn clear(&mut self) {
        self.cache.fill(None);
    }

    fn fetch(&mut self, id: ImageId, target: SizeF) -> Option<Arc<ImageData>> {
        if let Some(hit) = self.cache.get(id as usize).and_then(Option::as_ref) {
            return Some(hit.clone());
        }
        let src = self.srcs.get(id as usize)?.as_deref()?;
        let (bytes, _) = self.reader.asset(src)?;
        let w = target.w.max(1.0).round() as u32;
        let h = target.h.max(1.0).round() as u32;
        let image = decode_image_scaled(bytes, w, h)?;
        let arc = Arc::new(image);
        if let Some(slot) = self.cache.get_mut(id as usize) {
            *slot = Some(arc.clone());
        }
        Some(arc)
    }
}

struct BookRes<'a, 'm> {
    fonts: &'a FontBook,
    media: &'a mut Media<'m>,
}

impl Resources for BookRes<'_, '_> {
    fn glyph_alpha(
        &mut self,
        font: ebook_ir::FontId,
        gid: u16,
        px: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        self.fonts.rasterize(font, gid, px)
    }

    fn glyph_alpha_at(
        &mut self,
        font: ebook_ir::FontId,
        gid: u16,
        px: f32,
        dx: f32,
        dy: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        self.fonts.rasterize_at(font, gid, px, dx, dy)
    }

    fn image(&mut self, id: ImageId, target: SizeF) -> Option<Arc<ImageData>> {
        self.media.fetch(id, target)
    }
}

fn meso_images(out: &mut Vec<Outcome>) -> Result<(), String> {
    let epub = read("fixtures/images.epub")?;
    let font_bytes = read("fixtures/font/test.ttf")?;
    // 生产路径（`Engine::open`）用的是 `open_lazy`；这里也走它，别把
    // 预读字体的代价算进正常打开。
    let reader = EpubReader::open_lazy(&epub).map_err(|e| format!("images.epub: {e:?}"))?;
    let doc = reader
        .chapter(0)
        .map_err(|e| format!("images.epub chapter: {e:?}"))?;
    let mut fonts = FontBook::new();
    fonts
        .add(font_bytes.clone())
        .ok_or_else(|| String::from("fixtures/font/test.ttf: parse failed"))?;
    let sizes = Sizes(
        doc.images
            .iter()
            .map(|meta| {
                meta.size.or_else(|| {
                    meta.src
                        .as_deref()
                        .and_then(|src| reader.asset(src))
                        .and_then(|(bytes, _)| image_size(bytes))
                })
            })
            .collect(),
    );
    let c = constraint();
    let ir = {
        let env = LayoutEnv {
            measurer: &fonts,
            resources: &sizes,
        };
        Layout::new().layout(&doc, &env, &c)
    };
    let stats = ir.stats_with_doc(&doc);
    let page = ir
        .page(0)
        .ok_or_else(|| String::from("images.epub: no page"))?;
    let mut surface = RgbaSurface::from_page(page);
    let pixels = (surface.width() * surface.height()) as f64;
    let mut media = Media {
        reader: &reader,
        srcs: doc.images.iter().map(|m| m.src.clone()).collect(),
        cache: vec![None; doc.images.len()],
    };
    let glyphs = stats.glyphs as f64;
    let kb = epub.len() as f64 / 1024.0;
    let text_bytes = doc.text.len() as f64 / 1024.0;

    push(
        out,
        "meso/images/open-lazy",
        "meso/images",
        false,
        "KB",
        kb,
        measure(LIGHT, || {
            black_box(EpubReader::open_lazy(&epub).expect("open"));
        }),
    );
    // 对照：`open` 会把所有内嵌字体读进来。数字应该明显更高——它是“别在生产
    // 首屏路径上调用”的证据，不是目标。
    push(
        out,
        "meso/images/open-eager",
        "meso/images-eager",
        false,
        "KB",
        kb,
        measure(LIGHT, || {
            black_box(EpubReader::open(&epub).expect("open"));
        }),
    );
    push(
        out,
        "meso/images/chapter",
        "meso/images",
        false,
        "KB text",
        text_bytes,
        measure(LIGHT, || {
            black_box(reader.chapter(0).expect("chapter"));
        }),
    );
    push(
        out,
        "meso/images/layout",
        "meso/images",
        false,
        "glyph",
        glyphs,
        measure(LIGHT, || {
            let env = LayoutEnv {
                measurer: &fonts,
                resources: &sizes,
            };
            black_box(Layout::new().layout(&doc, &env, &c));
        }),
    );
    {
        let mut res = BookRes {
            fonts: &fonts,
            media: &mut media,
        };
        push(
            out,
            "meso/images/paint",
            "meso/images",
            false,
            "px",
            pixels,
            measure(LIGHT, || {
                surface.render_page(&ir, 0, &mut res).expect("paint");
                black_box(surface.pixel(0, 0));
            }),
        );
    }
    let (paint_phases, paint_total) = measure_phases(HEAVY, || {
        fonts.clear_caches();
        media.clear();
        let mut res = BookRes {
            fonts: &fonts,
            media: &mut media,
        };
        surface.render_page(&ir, 0, &mut res).expect("paint");
        black_box(surface.pixel(0, 0));
    });
    push(
        out,
        "meso/images/paint-cold",
        "meso/images",
        false,
        "px",
        pixels,
        paint_total,
    );
    add_phases(
        out,
        "meso/images/paint-cold",
        "meso/images/paint-cold",
        paint_total,
        &[
            ("glyph", paint_phases[Phase::Glyph.index()]),
            ("rect", paint_phases[Phase::Rect.index()]),
            ("image", paint_phases[Phase::Image.index()]),
        ],
        "px",
        pixels,
    );

    let mut run_total = || {
        let reader = EpubReader::open_lazy(&epub).expect("open");
        let doc = reader.chapter(0).expect("chapter");
        let mut fonts = FontBook::new();
        fonts.add(font_bytes.clone()).ok_or("font").expect("font");
        let sizes = Sizes(
            doc.images
                .iter()
                .map(|meta| {
                    meta.size.or_else(|| {
                        meta.src.as_deref().and_then(|src| {
                            reader
                                .asset_owned(src)
                                .and_then(|(bytes, _)| image_size(&bytes))
                        })
                    })
                })
                .collect(),
        );
        let env = LayoutEnv {
            measurer: &fonts,
            resources: &sizes,
        };
        let ir = Layout::new().layout(&doc, &env, &c);
        let page = ir.page(0).expect("page");
        let mut surface = RgbaSurface::from_page(page);
        let mut media = Media {
            reader: &reader,
            srcs: doc.images.iter().map(|m| m.src.clone()).collect(),
            cache: vec![None; doc.images.len()],
        };
        let mut res = BookRes {
            fonts: &fonts,
            media: &mut media,
        };
        surface.render_page(&ir, 0, &mut res).expect("paint");
        black_box((surface.pixel(0, 0), ir.stats().glyphs));
    };
    let alloc = super::alloc_stats(&mut run_total);
    add(
        out,
        Outcome {
            name: String::from("meso/images/total"),
            group: String::from("meso/images"),
            total: true,
            unit: "page",
            units: 1.0,
            summary: measure(TOTAL, &mut run_total),
            bytes: Some(alloc.peak),
            counters: vec![
                ("nodes", stats.nodes.to_string()),
                ("lines", stats.lines.to_string()),
                ("glyphs", stats.glyphs.to_string()),
                ("ops", stats.ops.to_string()),
                ("images", doc.images.len().to_string()),
                ("allocs", alloc.allocs.to_string()),
                ("alloc_bytes", alloc.bytes.to_string()),
            ],
        },
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// micro：单位工作量的成本
// ---------------------------------------------------------------------------

fn micro_font(out: &mut Vec<Outcome>) -> Result<(), String> {
    let font_bytes = read("fixtures/font/test.ttf")?;
    let mut fonts = FontBook::new();
    let fid = fonts
        .add(font_bytes.clone())
        .ok_or_else(|| String::from("fixtures/font/test.ttf: parse failed"))?;
    let text: String =
        "The quick brown fox jumps over the lazy dog, then stops to read. ".repeat(24);
    let mut out_glyphs = Vec::new();
    let width = TextMeasurer::shape(&fonts, &text, fid, 16.0, &mut out_glyphs);
    let glyphs = out_glyphs.len() as f64;
    black_box(width);

    push(
        out,
        "micro/shape/miss",
        "micro/shape",
        false,
        "glyph",
        glyphs,
        measure(LIGHT, || {
            fonts.clear_caches();
            let mut glyphs = Vec::new();
            let w = TextMeasurer::shape(&fonts, &text, fid, 16.0, &mut glyphs);
            black_box((w, glyphs.len()));
        }),
    );
    push(
        out,
        "micro/shape/hit",
        "micro/shape",
        false,
        "glyph",
        glyphs,
        measure(LIGHT, || {
            let mut glyphs = Vec::new();
            let w = TextMeasurer::shape(&fonts, &text, fid, 16.0, &mut glyphs);
            black_box((w, glyphs.len()));
        }),
    );

    let gid = TextMeasurer::glyph_id(&fonts, 'A', fid);
    fonts.clear_caches();
    let warm = fonts.rasterize_at(fid, gid, 16.0, 0.0, 0.0);
    let px = warm
        .as_ref()
        .map(|bitmap| (bitmap.w as f64 * bitmap.h as f64).max(1.0))
        .unwrap_or(1.0);
    push(
        out,
        "micro/raster/miss",
        "micro/raster",
        false,
        "px",
        px,
        measure_with_setup(
            LIGHT,
            || fonts.clear_caches(),
            || {
                black_box(fonts.rasterize_at(fid, gid, 16.0, 0.0, 0.0));
            },
        ),
    );
    push(
        out,
        "micro/raster/hit",
        "micro/raster",
        false,
        "px",
        px,
        measure(LIGHT, || {
            black_box(fonts.rasterize_at(fid, gid, 16.0, 0.0, 0.0));
        }),
    );
    Ok(())
}

fn micro_codec(out: &mut Vec<Outcome>) -> Result<(), String> {
    let epub = read("fixtures/en.epub")?;
    let font_bytes = read("fixtures/font/test.ttf")?;
    let mut src = MemorySource::new();
    src.insert("en.epub", epub);
    let opened = ebook_format::open(&src).map_err(|e| format!("en.epub: {e:?}"))?;
    let doc = opened
        .chapter(&src, 0)
        .map_err(|e| format!("en.epub chapter: {e:?}"))?;
    let mut fonts = FontBook::new();
    fonts
        .add(font_bytes.clone())
        .ok_or_else(|| String::from("fixtures/font/test.ttf: parse failed"))?;
    let env = LayoutEnv {
        measurer: &fonts,
        resources: &NoImageSizes,
    };
    let ir = Layout::new().layout(&doc, &env, &constraint());
    let encoded = codec::to_bytes(&ir).map_err(|e| format!("encode: {e:?}"))?;
    let ops = ir.stats().ops as f64;
    let kb = encoded.len() as f64 / 1024.0;

    push(
        out,
        "micro/codec/encode",
        "micro/codec",
        false,
        "op",
        ops,
        measure(LIGHT, || {
            black_box(codec::to_bytes(&ir).expect("encode"));
        }),
    );
    push(
        out,
        "micro/codec/decode",
        "micro/codec",
        false,
        "KB IR",
        kb,
        measure(LIGHT, || {
            black_box(codec::decode::<LayoutResult>(&encoded).expect("decode"));
        }),
    );
    Ok(())
}

struct OneImage(Arc<ImageData>);

impl Resources for OneImage {
    fn glyph_alpha(
        &mut self,
        _font: ebook_ir::FontId,
        _gid: u16,
        _px: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        None
    }

    fn image(&mut self, _id: ImageId, _target: SizeF) -> Option<Arc<ImageData>> {
        Some(self.0.clone())
    }
}

fn micro_image(out: &mut Vec<Outcome>) -> Result<(), String> {
    // 3000×2000：6 MP，完整 RGBA 24 MB；页面实际只需要 1000 px 宽。
    let png = bench_png(3000, 2000, |x, y| {
        (
            (x * 255 / 2999) as u8,
            (y * 255 / 1999) as u8,
            ((x + y) & 0xff) as u8,
        )
    });
    let full = decode_image(&png).ok_or_else(|| String::from("bench png decode failed"))?;
    let scaled = decode_image_scaled(&png, 1000, 667)
        .ok_or_else(|| String::from("bench png scaled failed"))?;
    let px = (full.w as f64) * (full.h as f64);

    let decode_peak = peak_bytes(|| {
        black_box(decode_image(&png).expect("decode"));
    });
    push(
        out,
        "micro/image/png-decode",
        "micro/image",
        false,
        "px",
        px,
        measure(HEAVY, || {
            black_box(decode_image(&png).expect("decode"));
        }),
    );
    out.last_mut().expect("png-decode").bytes = Some(decode_peak);
    let scaled_peak = peak_bytes(|| {
        black_box(decode_image_scaled(&png, 1000, 667).expect("scaled"));
    });
    push(
        out,
        "micro/image/png-downsample",
        "micro/image",
        false,
        "px",
        px,
        measure(HEAVY, || {
            black_box(decode_image_scaled(&png, 1000, 667).expect("decode"));
        }),
    );
    out.last_mut().expect("png-downsample").bytes = Some(scaled_peak);

    if let Ok(jpeg) = read("fixtures/media/go-video-001-q50-420.jpg") {
        if let Some(size) = image_size(&jpeg) {
            let jpeg_px = size.w as f64 * size.h as f64;
            push(
                out,
                "micro/image/jpeg-decode",
                "micro/image",
                false,
                "px",
                jpeg_px,
                measure(LIGHT, || {
                    black_box(decode_image(&jpeg).expect("decode"));
                }),
            );
        }
    }

    let mut surface = RgbaSurface::new(480, 640);
    let rect = RectF::new(0.0, 0.0, 480.0, 320.0);
    let target_px = 480.0 * 320.0;
    let mut full_res = OneImage(Arc::new(full));
    push(
        out,
        "micro/image/blit-full",
        "micro/image",
        false,
        "px",
        target_px,
        measure(LIGHT, || {
            surface.clear(Rgba8::WHITE);
            surface.image(0, rect, Fit::Contain, &mut full_res);
            black_box(surface.pixel(240, 160));
        }),
    );
    let mut scaled_res = OneImage(Arc::new(scaled));
    push(
        out,
        "micro/image/blit-scaled",
        "micro/image",
        false,
        "px",
        target_px,
        measure(LIGHT, || {
            surface.clear(Rgba8::WHITE);
            surface.image(0, rect, Fit::Contain, &mut scaled_res);
            black_box(surface.pixel(240, 160));
        }),
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// macro：产品级场景（打开、首屏、滚动帧、内存）
// ---------------------------------------------------------------------------

fn macro_engine(out: &mut Vec<Outcome>) -> Result<(), String> {
    let font_bytes = read("fixtures/font/test.ttf")?;
    let epub = read("fixtures/images.epub")?;
    // 合成一本足够长的书：同一段英文重复 60 次，切成 6 章。
    let para = String::from(
        "A reader should turn a page without waiting. This paragraph exists to give \
         the layout engine enough text to break into many lines, and to keep the \
         screen full while scrolling through the chapter. ",
    );
    let body = para.repeat(120);
    let chapter_text = body.repeat(10);

    let open_epub = || {
        let engine = Engine::open(epub.clone(), "images.epub").expect("open");
        black_box(engine.chapter_count());
    };
    push(
        out,
        "macro/epub/open",
        "macro/epub",
        false,
        "KB",
        epub.len() as f64 / 1024.0,
        measure(
            Cfg {
                iters: 9,
                warmup: 2,
                reps: 1,
            },
            open_epub,
        ),
    );

    let first_screen = || {
        let mut engine = Engine::open(epub.clone(), "images.epub").expect("open");
        engine
            .flow_begin(Viewport::new(480.0, 800.0), Style::default())
            .expect("flow");
        let bitmap = engine
            .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
            .expect("tile");
        black_box((bitmap.width, bitmap.height, bitmap.rgba.len()));
    };
    let mut row = Outcome {
        name: String::from("macro/epub/first-screen"),
        group: String::from("macro/epub"),
        total: false,
        unit: "frame",
        units: 1.0,
        summary: measure(
            Cfg {
                iters: 7,
                warmup: 1,
                reps: 1,
            },
            first_screen,
        ),
        bytes: Some(peak_bytes(first_screen)),
        counters: Vec::new(),
    };
    row.counters.push(("frame_px", (480 * 800).to_string()));
    add(out, row);

    // 长章首帧：`flow_tile` 目前会先把整章排完再取窗口，所以这一项是
    // O(章长) 的。它和下面的滚动帧分开，是为了让“首帧随章长线性增长”
    // 一直可见——只测预热后的滚动帧会把这个问题藏起来。
    let chapter_chars = chapter_text.chars().count() as f64;
    let long_engine: std::cell::RefCell<Option<Engine>> = std::cell::RefCell::new(None);
    push(
        out,
        "macro/book/first-tile",
        "macro/book",
        false,
        "char",
        chapter_chars,
        measure_with_setup(
            Cfg {
                iters: 5,
                warmup: 1,
                reps: 1,
            },
            || {
                let mut engine = Engine::new_book("bench");
                engine.register_font(font_bytes.clone()).expect("font");
                for index in 0..6 {
                    engine
                        .append_chapter(&format!("chapter {index}"), &chapter_text)
                        .expect("append_chapter");
                }
                *long_engine.borrow_mut() = Some(engine);
            },
            || {
                let mut slot = long_engine.borrow_mut();
                let engine = slot.as_mut().expect("engine");
                engine
                    .flow_begin(Viewport::new(480.0, 800.0), Style::default())
                    .expect("flow_begin");
                let bitmap = engine
                    .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
                    .expect("tile");
                black_box(bitmap.rgba.len());
            },
        ),
    );
    out.last_mut()
        .expect("first-tile")
        .counters
        .push(("chars", chapter_text.chars().count().to_string()));

    // 持久化重开：同一个 store 第二次打开同一本书，整章 IR 从存储里读，
    // 不再重排。warmup 已经把那一条写进去，采到的都是“重开”的稳态。
    let store = Arc::new(BenchStore::default());
    let reopen = || {
        let mut engine = Engine::new_book("bench");
        engine.set_store(Some(store.clone()));
        engine.register_font(font_bytes.clone()).expect("font");
        for index in 0..6 {
            engine
                .append_chapter(&format!("chapter {index}"), &chapter_text)
                .expect("append");
        }
        engine
            .flow_begin(Viewport::new(480.0, 800.0), Style::default())
            .expect("flow");
        engine
            .layout_flow(0, Viewport::new(480.0, 800.0), Style::default())
            .expect("layout_flow");
        black_box(engine.store_stats());
        let bitmap = engine
            .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
            .expect("tile");
        black_box(bitmap.rgba.len());
    };
    // 冷启动只看首屏：不先 `layout_flow` 排整章。真实阅读器打开书就是这样，
    // 首屏必须能在不知道整章多长的情况下画出来（前缀记录 + 有界排版）。
    let screen = || {
        let mut engine = Engine::new_book("bench");
        engine.set_store(Some(store.clone()));
        engine.register_font(font_bytes.clone()).expect("font");
        for index in 0..6 {
            engine
                .append_chapter(&format!("chapter {index}"), &chapter_text)
                .expect("append");
        }
        engine
            .flow_begin(Viewport::new(480.0, 800.0), Style::default())
            .expect("flow");
        let bitmap = engine
            .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
            .expect("tile");
        black_box(bitmap.rgba.len());
    };
    push(
        out,
        "macro/book/reopen-screen",
        "macro/book",
        false,
        "char",
        chapter_text.chars().count() as f64,
        measure(
            Cfg {
                iters: 5,
                warmup: 1,
                reps: 1,
            },
            screen,
        ),
    );
    push(
        out,
        "macro/book/reopen",
        "macro/book",
        false,
        "char",
        chapter_text.chars().count() as f64,
        measure(
            Cfg {
                iters: 5,
                warmup: 1,
                reps: 1,
            },
            reopen,
        ),
    );

    // 长书滚动：预热后逐帧计时，p90 就是“会不会掉帧”。
    //
    // 两档步长：400 px 是「翻半屏」（没得复用的上界），40 px 是手指真的在滑
    // （上一帧的像素九成还能用）。后者才是滚动这条路的常态，也是脏矩形复用
    // 值不值钱的判据。
    let scroll = |step: f32| -> Result<(Vec<u64>, ebook_reader::MemoryUsage), String> {
        let mut engine = Engine::new_book("bench");
        engine
            .register_font(font_bytes.clone())
            .map_err(|e| e.to_string())?;
        for index in 0..6 {
            engine
                .append_chapter(&format!("chapter {index}"), &chapter_text)
                .map_err(|e| format!("append_chapter: {e:?}"))?;
        }
        engine
            .flow_begin(Viewport::new(480.0, 800.0), Style::default())
            .map_err(|e| format!("flow_begin: {e:?}"))?;
        let first = engine
            .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
            .map_err(|e| format!("tile: {e:?}"))?;
        black_box((first.width, first.height, first.rgba.len()));
        // 首帧只排了前缀；宿主的正常动作是紧接着预热整章（首帧已经上屏）。
        // 不做这一步，整章排版会落进下面的计时循环里，把“滚动帧”测成一次排版。
        engine
            .flow_prefetch(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0)
            .map_err(|e| format!("prefetch: {e:?}"))?;

        let mut frames = Vec::new();
        let mut y = 0.0f32;
        for _ in 0..40 {
            let start = std::time::Instant::now();
            let bitmap = engine
                .flow_tile(FlowPos { spine: 0, y }, 800.0, 1.0, 0, 0, false)
                .map_err(|e| format!("tile: {e:?}"))?;
            frames.push(start.elapsed().as_nanos() as u64);
            black_box(bitmap.rgba.len());
            y += step;
        }
        Ok((frames, engine.memory_usage()))
    };
    let (frames, usage) = scroll(400.0)?;
    add(
        out,
        scroll_row("macro/book/scroll", "macro/book", &frames, &usage),
    );
    let (frames, usage) = scroll(40.0)?;
    add(
        out,
        scroll_row("macro/book/scroll-fine", "macro/book", &frames, &usage),
    );
    Ok(())
}

/// 滚动帧那一行：单位是帧，附带内存分布。
fn scroll_row(
    name: &str,
    group: &str,
    frames: &[u64],
    usage: &ebook_reader::MemoryUsage,
) -> Outcome {
    let mut row = Outcome {
        name: String::from(name),
        group: String::from(group),
        total: false,
        unit: "frame",
        units: 1.0,
        summary: super::stats::summarize(frames),
        bytes: None,
        counters: vec![
            ("frames", frames.len().to_string()),
            ("layout_bytes", usage.layout_bytes.to_string()),
            ("chapters_bytes", usage.chapters_bytes.to_string()),
            ("flow_bytes", usage.flow_bytes.to_string()),
            ("image_bytes", usage.image_bytes.to_string()),
            ("font_bytes", usage.font_bytes.to_string()),
            ("tile_bytes", usage.tile_bytes.to_string()),
            ("total_bytes", usage.total_bytes.to_string()),
        ],
    };
    row.counters.push(("frame_px", (480 * 800).to_string()));
    row
}

// ---------------------------------------------------------------------------
// 中文：产品动作
// ---------------------------------------------------------------------------

/// 中文不是“换一本书”：字形成本高、用字分散、字号是最常改的设置。
/// 这三个用例分别盯首屏、滚动帧、拖字号。
fn macro_zh(out: &mut Vec<Outcome>) -> Result<(), String> {
    let font_bytes = read("fixtures/font/zh.ttf")?;
    let epub = read("fixtures/zh-novel.epub")?;
    // 正文从夹具里取：字和子集字体是同一套生成脚本产出的，不会出现缺字方框。
    let text0 = zh_chapter_text(&epub, 0)?;
    let text1 = zh_chapter_text(&epub, 1)?;

    let open = || {
        let mut engine = Engine::open(epub.clone(), "zh-novel.epub").expect("open");
        engine.register_font(font_bytes.clone()).expect("font");
        engine
    };

    let first_screen = || {
        let mut engine = open();
        engine
            .flow_begin(Viewport::new(480.0, 800.0), Style::default())
            .expect("flow");
        let bitmap = engine
            .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
            .expect("tile");
        black_box((bitmap.width, bitmap.height, bitmap.rgba.len()));
    };
    let mut row = Outcome {
        name: String::from("macro/zh/first-screen"),
        group: String::from("macro/zh"),
        total: false,
        unit: "frame",
        units: 1.0,
        summary: measure(
            Cfg {
                iters: 7,
                warmup: 1,
                reps: 1,
            },
            first_screen,
        ),
        bytes: Some(peak_bytes(first_screen)),
        counters: Vec::new(),
    };
    row.counters.push(("frame_px", (480 * 800).to_string()));
    add(out, row);

    // 重开：整章 IR + 字形位图都从 store 回来。中文的这笔账比英文大一个量级。
    let store = Arc::new(BenchStore::default());
    let reopen = || {
        let mut engine = Engine::new_book("bench");
        engine.set_store(Some(store.clone()));
        engine.register_font(font_bytes.clone()).expect("font");
        for (index, text) in [&text0, &text1].into_iter().enumerate() {
            engine
                .append_chapter(&format!("chapter {index}"), text)
                .expect("append");
        }
        engine
            .flow_begin(Viewport::new(480.0, 800.0), Style::default())
            .expect("flow");
        engine
            .layout_flow(0, Viewport::new(480.0, 800.0), Style::default())
            .expect("layout_flow");
        black_box(engine.store_stats());
        let bitmap = engine
            .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
            .expect("tile");
        black_box(bitmap.rgba.len());
    };
    // 冷启动只看首屏：`flow_begin` + 第一帧，不先排整章。前缀记录让这一步
    // 只解一屏的 IR（几十 KB），而不是整章（中文一章几 MB）。
    let screen = || {
        let mut engine = Engine::new_book("bench");
        engine.set_store(Some(store.clone()));
        engine.register_font(font_bytes.clone()).expect("font");
        for (index, text) in [&text0, &text1].into_iter().enumerate() {
            engine
                .append_chapter(&format!("chapter {index}"), text)
                .expect("append");
        }
        engine
            .flow_begin(Viewport::new(480.0, 800.0), Style::default())
            .expect("flow");
        let bitmap = engine
            .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
            .expect("tile");
        black_box(bitmap.rgba.len());
    };
    push(
        out,
        "macro/zh/reopen-screen",
        "macro/zh",
        false,
        "char",
        text0.chars().count() as f64,
        measure(
            Cfg {
                iters: 5,
                warmup: 1,
                reps: 1,
            },
            screen,
        ),
    );
    push(
        out,
        "macro/zh/reopen",
        "macro/zh",
        false,
        "char",
        text0.chars().count() as f64,
        measure(
            Cfg {
                iters: 5,
                warmup: 1,
                reps: 1,
            },
            reopen,
        ),
    );

    // 滚动帧：预热后逐帧计时，p90 就是“会不会掉帧”。
    // 用一个 2.8 万字的长章，40 帧 × 400px 不会跨章——跨章会触发整章实测，
    // 那是另一件事（`meso/zh/layout` 里量着），不该混进“一帧多少钱”。
    let scroll = |step: f32| -> Result<(Vec<u64>, ebook_reader::MemoryUsage), String> {
        let mut engine = Engine::new_book("bench");
        engine
            .register_font(font_bytes.clone())
            .map_err(|e| e.to_string())?;
        let long = text0.repeat(4);
        for index in 0..2 {
            engine
                .append_chapter(&format!("chapter {index}"), &long)
                .map_err(|e| format!("append_chapter: {e:?}"))?;
        }
        engine
            .flow_begin(Viewport::new(480.0, 800.0), Style::default())
            .map_err(|e| format!("flow_begin: {e:?}"))?;
        let first = engine
            .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
            .map_err(|e| format!("tile: {e:?}"))?;
        black_box((first.width, first.height, first.rgba.len()));
        engine
            .flow_prefetch(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0)
            .map_err(|e| format!("prefetch: {e:?}"))?;

        let mut frames = Vec::new();
        let mut y = 0.0f32;
        for _ in 0..40 {
            let start = std::time::Instant::now();
            let bitmap = engine
                .flow_tile(FlowPos { spine: 0, y }, 800.0, 1.0, 0, 0, false)
                .map_err(|e| format!("tile: {e:?}"))?;
            frames.push(start.elapsed().as_nanos() as u64);
            black_box(bitmap.rgba.len());
            y += step;
        }
        Ok((frames, engine.memory_usage()))
    };
    // 中文一帧的像素量是英文的 1.8 倍（同一屏汉字更多、更密），所以脏矩形
    // 复用在这里的绝对值更大。
    let (frames, usage) = scroll(400.0)?;
    add(
        out,
        scroll_row("macro/zh/scroll", "macro/zh", &frames, &usage),
    );
    let (frames, usage) = scroll(40.0)?;
    add(
        out,
        scroll_row("macro/zh/scroll-fine", "macro/zh", &frames, &usage),
    );

    // 拖字号：中文阅读器最常改的设置。每步都是一屏新排版 + 新字形。
    // 字号目前没有量化档位，所以每一步都会重建这一屏的全部字形位图。
    let steps = 6;
    let drag = || {
        let mut engine = open();
        for step in 0..steps {
            let style = Style {
                font_scale: 1.0 + step as f32 * 0.02,
                ..Style::default()
            };
            engine
                .flow_begin(Viewport::new(480.0, 800.0), style)
                .expect("flow_begin");
            let bitmap = engine
                .flow_tile(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0, 0, 0, false)
                .expect("tile");
            black_box(bitmap.rgba.len());
        }
    };
    push(
        out,
        "macro/zh/font-size-drag",
        "macro/zh",
        false,
        "step",
        steps as f64,
        measure(
            Cfg {
                iters: 5,
                warmup: 1,
                reps: 1,
            },
            drag,
        ),
    );
    Ok(())
}

/// 取中文基准书某一章的正文。`append_chapter` 要的是纯文本，排版要的是
/// `StyledDoc`，这里统一从格式层取，保证和夹具里的字完全一致。
fn zh_chapter_text(epub: &[u8], index: usize) -> Result<String, String> {
    let mut src = MemorySource::new();
    src.insert("zh-novel.epub", epub.to_vec());
    let opened = ebook_format::open(&src).map_err(|e| format!("zh-novel.epub: {e:?}"))?;
    let doc = opened
        .chapter(&src, index)
        .map_err(|e| format!("zh-novel.epub chapter {index}: {e:?}"))?;
    Ok(doc.text.clone())
}

// ---------------------------------------------------------------------------
// 夹具生成
// ---------------------------------------------------------------------------

/// 生成一张 RGB8 PNG。deflate 用 stored block，避免给 xtask 加压缩依赖；
/// 这里只关心解码/降采样的真实像素量，不关心文件大小。
fn bench_png(w: u32, h: u32, pixel: impl Fn(u32, u32) -> (u8, u8, u8)) -> Vec<u8> {
    let stride = 1 + w as usize * 3;
    let mut raw = Vec::with_capacity(stride * h as usize);
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            let (r, g, b) = pixel(x, y);
            raw.extend_from_slice(&[r, g, b]);
        }
    }
    let mut zlib = Vec::with_capacity(raw.len() + raw.len() / 65_535 * 5 + 16);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut rest = &raw[..];
    while !rest.is_empty() {
        let n = rest.len().min(65_535);
        let last = n == rest.len();
        zlib.push(u8::from(last));
        zlib.extend_from_slice(&(n as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(n as u16)).to_le_bytes());
        zlib.extend_from_slice(&rest[..n]);
        rest = &rest[n..];
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 128);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &zlib);
    png_chunk(&mut png, b"IEND", &[]);
    png
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = 0xffff_ffffu32;
    crc = crc32(crc, kind);
    crc = crc32(crc, data);
    out.extend_from_slice(&(crc ^ 0xffff_ffff).to_be_bytes());
}

fn crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in bytes {
        a = (a + byte as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}
