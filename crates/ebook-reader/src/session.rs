//! 一个窗口的会话：列（哪些章、各自在列里的位置）和帧（这一屏要画的瓦片）。
//!
//! 这一层把「章高」和「像素」的账放在一起算，宿主只剩下滚动位置、手势和壳：
//!
//! - 列坐标是宿主滚动容器的坐标：`offset` 是视口顶边，`content_height` 是
//!   已挂载的这几章的总高。章高来自实测（[`Engine::view_chapter`]），不是估计。
//! - 向上扩列时，新章加在列首，旧内容整体下移；`offset` 同帧加上新章高，
//!   于是同一段文字仍在视口顶边，宿主只需要把滚动值设成 `frame.offset`。
//! - 瓦片是引擎画的、按列坐标排好的内存位图。同一块瓦片不重画；换主题、
//!   换字号、换视口才整批作废。
//!
//! 这里不碰文件系统，也不把全书高度当真：`content_height` 只覆盖挂载窗口，
//! 远跳由宿主调 [`ViewSession::open`] 重开一列。全书总高仍用
//! [`Engine::view_total_estimate`]，只给滚动条。
//!
//! 会话**不拥有** `Engine`：ABI/宿主本来就各持一个引擎句柄，会话只保存列和
//! 帧的状态。每次调用把 `&mut Engine` 传进来，避免为了加会话把引擎搬家。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::engine::Engine;
use crate::types::{clamp_scale, Bitmap, EngineError, Style, ViewPos, Viewport};
use crate::WindowOptions;

/// 一帧里的选择：只画字，还是连图一起画。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameOptions {
    /// `true` 时图片位置留纸色，帧只含文字。宿主可以先拿这一版，静下来再要
    /// 完整版。
    pub skip_images: bool,
}

/// 帧里的一块瓦片。`y` 是章内坐标，`top` 是列坐标；`bitmap` 在所有帧之间
/// 共享，命中缓存时不会复制像素。
#[derive(Clone, Debug)]
pub struct FrameTile {
    /// 这块像素的身份。换主题/字号/视口/正文之后它会变；同一帧之间不变。
    /// 宿主用它把已经拿走的像素留在自己的缓存里。
    pub key: u64,
    pub spine: u32,
    pub y: f32,
    pub top: f32,
    pub height: f32,
    pub bitmap: Arc<Bitmap>,
    pub skip_images: bool,
}

/// 一帧：列顶边、列总高，以及覆盖视口（外加一块瓦片的余量）的瓦片。
#[derive(Clone, Debug)]
pub struct Frame {
    /// 视口顶边在列坐标里的位置。扩列后它可能变大；宿主应把滚动值设成它。
    pub offset: f32,
    /// 已挂载窗口的总高。宿主拿它当滚动容器的内容高度。
    pub content_height: f32,
    pub viewport_height: f32,
    /// 按 `top` 升序。
    pub tiles: Vec<FrameTile>,
    /// 每调用一次 `frame` 加一。宿主用它丢掉晚到的旧帧。
    pub generation: u64,
    /// 像素身份版本。换主题/字号/视口/正文时变；和 `FrameTile::key` 一起用。
    pub revision: u64,
    /// 这一帧命中/未命中会话缓存的瓦片数。
    pub hits: u64,
    pub misses: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    spine: u32,
    /// 章顶在列坐标里的位置。
    top: f32,
    height: f32,
}

#[derive(Clone, Debug, Default)]
struct Column {
    spans: Vec<Span>,
    height: f32,
}

impl Column {
    fn reset(&mut self, spine: u32, height: f32) {
        self.spans.clear();
        self.spans.push(Span {
            spine,
            top: 0.0,
            height,
        });
        self.height = height;
    }

    /// 在前面加一章。旧内容整体下移，调用方负责把 `offset` 加上 `height`。
    fn prepend(&mut self, spine: u32, height: f32) {
        for span in &mut self.spans {
            span.top += height;
        }
        self.spans.insert(
            0,
            Span {
                spine,
                top: 0.0,
                height,
            },
        );
        self.height += height;
    }

    fn append(&mut self, spine: u32, height: f32) {
        let top = self.height;
        self.spans.push(Span { spine, top, height });
        self.height += height;
    }

    fn first(&self) -> Option<Span> {
        self.spans.first().copied()
    }

    fn last(&self) -> Option<Span> {
        self.spans.last().copied()
    }

    /// 旧列里从 `spine` 开始的章在新列坐标里的下移量：等于挂在它前面的章的总高。
    fn shift_before(&self, spine: u32) -> f32 {
        self.spans
            .iter()
            .take_while(|span| span.spine < spine)
            .map(|span| span.height)
            .sum()
    }

    /// 列坐标 → (章, 章内 y)。落在列尾时给最后一章的末尾。
    fn pos_at(&self, offset: f32) -> Option<ViewPos> {
        for span in &self.spans {
            if offset < span.top + span.height {
                return Some(ViewPos {
                    spine: span.spine,
                    y: (offset - span.top).clamp(0.0, span.height),
                });
            }
        }
        self.last().map(|span| ViewPos {
            spine: span.spine,
            y: span.height,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct TileKey {
    spine: u32,
    y_bits: u32,
    height_bits: u32,
    skip_images: bool,
}

#[derive(Clone, Debug)]
struct CachedTile {
    bitmap: Arc<Bitmap>,
    used: u64,
}

struct TileStore {
    entries: HashMap<TileKey, CachedTile>,
    bytes: usize,
    limit: usize,
    tick: u64,
}

impl TileStore {
    fn new(limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            limit,
            tick: 0,
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn get(&mut self, key: TileKey) -> Option<Arc<Bitmap>> {
        self.tick += 1;
        let tick = self.tick;
        let entry = self.entries.get_mut(&key)?;
        entry.used = tick;
        Some(entry.bitmap.clone())
    }

    fn insert(&mut self, key: TileKey, bitmap: Arc<Bitmap>) {
        let size = bitmap.rgba.len();
        if let Some(previous) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(previous.bitmap.rgba.len());
        }
        self.tick += 1;
        self.entries.insert(
            key,
            CachedTile {
                bitmap,
                used: self.tick,
            },
        );
        self.bytes += size;
    }

    /// 只在这个键不是当前帧要用的瓦片时才淘汰。
    fn evict(&mut self, keep: &HashSet<TileKey>) {
        while self.bytes > self.limit {
            let mut victim = None;
            let mut oldest = u64::MAX;
            for (key, entry) in &self.entries {
                if keep.contains(key) {
                    continue;
                }
                if entry.used < oldest {
                    oldest = entry.used;
                    victim = Some(*key);
                }
            }
            let Some(key) = victim else {
                break;
            };
            if let Some(entry) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(entry.bitmap.rgba.len());
            }
        }
    }
}

/// 一本书的阅读窗口：列 + 帧缓存。
///
/// 用法：
/// 1. `ViewSession::new(viewport, style)`；
/// 2. `open(&mut engine, saved_pos)` 或 `open_spine(&mut engine, 0)`；
/// 3. 宿主滚动时 `scroll_to_offset(&mut engine, y)`（或手势增量
///    `scroll_by(&mut engine, dy)`）；
/// 4. `frame(&mut engine)` 拿瓦片，按 `tile.top` 摆；把 `frame.offset` 设回
///    滚动容器。
pub struct ViewSession {
    viewport: Viewport,
    style: Style,
    /// 是否已经对这个视口/样式调过 `view_begin`。
    begun: bool,
    scale: f32,
    ink: u32,
    paper: u32,
    bold: bool,
    tile_height: f32,
    column: Column,
    offset: f32,
    tiles: TileStore,
    generation: u64,
    revision: u64,
}

impl ViewSession {
    /// 建立一个窗口。第一次 `open` / `frame` 时才调 `view_begin`。
    pub fn new(viewport: Viewport, style: Style) -> Self {
        let tile_height = default_tile_height(viewport);
        Self {
            viewport,
            style,
            begun: false,
            scale: 1.0,
            ink: 0,
            paper: 0,
            bold: false,
            tile_height,
            column: Column::default(),
            offset: 0.0,
            tiles: TileStore::new(32 * 1024 * 1024),
            generation: 0,
            revision: 0,
        }
    }

    pub fn position(&self) -> Option<ViewPos> {
        self.column.pos_at(self.offset)
    }

    /// 当前视口顶边的列坐标。
    pub fn offset(&self) -> f32 {
        self.offset
    }

    /// 已挂载窗口的总高。
    pub fn content_height(&self) -> f32 {
        self.column.height
    }

    pub fn viewport_height(&self) -> f32 {
        self.viewport.height
    }

    /// 一章在已挂载列里的顶边；没挂载时 `None`。
    pub fn chapter_top(&self, spine: u32) -> Option<f32> {
        self.column
            .spans
            .iter()
            .find(|span| span.spine == spine)
            .map(|span| span.top)
    }

    /// 一章在已挂载列里的实测高度；没挂载时 `None`。
    pub fn chapter_height(&self, spine: u32) -> Option<f32> {
        self.column
            .spans
            .iter()
            .find(|span| span.spine == spine)
            .map(|span| span.height)
    }

    /// 列里最后一章的 spine；还没开列时 `None`。
    pub fn last_spine(&self) -> Option<u32> {
        self.column.last().map(|span| span.spine)
    }

    pub fn tile_height(&self) -> f32 {
        self.tile_height
    }

    pub fn set_tile_height(&mut self, height: f32) {
        let height = if height.is_finite() && height > 32.0 {
            height
        } else {
            default_tile_height(self.viewport)
        };
        if (height - self.tile_height).abs() > 0.01 {
            self.tile_height = height;
            self.tiles.clear();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// 会话缓存的字节上限。
    pub fn set_cache_limit(&mut self, bytes: usize) {
        self.tiles.limit = bytes;
        self.tiles.evict(&HashSet::new());
    }

    pub fn cache_bytes(&self) -> usize {
        self.tiles.bytes
    }

    pub fn set_scale(&mut self, scale: f32) {
        let scale = clamp_scale(scale);
        if (scale - self.scale).abs() > f32::EPSILON {
            self.scale = scale;
            self.tiles.clear();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn set_theme(&mut self, ink: u32, paper: u32, bold: bool) {
        if self.ink != ink || self.paper != paper || self.bold != bold {
            self.ink = ink;
            self.paper = paper;
            self.bold = bold;
            self.tiles.clear();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// 视口或样式换了：把当前位置翻译成新列里的同一段文字。
    pub fn set_view(
        &mut self,
        engine: &mut Engine,
        viewport: Viewport,
        style: Style,
    ) -> Result<(), EngineError> {
        if viewport == self.viewport && style == self.style {
            return Ok(());
        }
        let anchor = self.position().unwrap_or(ViewPos { spine: 0, y: 0.0 });
        engine.view_begin(viewport, style)?;
        self.viewport = viewport;
        self.style = style;
        self.begun = true;
        self.tiles.clear();
        self.revision = self.revision.wrapping_add(1);
        self.column = Column::default();
        self.open_after_begin(engine, anchor)
    }

    /// 重新开一列，把 `pos` 放在视口顶边。位置是章内坐标，跨章/远跳都走这里。
    pub fn open(&mut self, engine: &mut Engine, pos: ViewPos) -> Result<(), EngineError> {
        self.sync_begin(engine)?;
        self.open_after_begin(engine, pos)
    }

    pub fn open_spine(&mut self, engine: &mut Engine, spine: u32) -> Result<(), EngineError> {
        self.open(engine, ViewPos { spine, y: 0.0 })
    }

    /// 引擎里的正文变了（在线书的一章到达、窗口替换）。清掉像素和列，按
    /// 当前章内位置重开；同一段文字仍尽量留在视口顶边。
    pub fn content_changed(&mut self, engine: &mut Engine) -> Result<(), EngineError> {
        let pos = self.position().unwrap_or(ViewPos { spine: 0, y: 0.0 });
        self.tiles.clear();
        self.revision = self.revision.wrapping_add(1);
        self.column = Column::default();
        if self.begun {
            self.open_after_begin(engine, pos)
        } else {
            self.open(engine, pos)
        }
    }

    /// 替换一章并让列失效。`Engine::replace_chapter` 的封装，宿主不必记得
    /// 在改完正文后通知会话。
    pub fn replace_chapter(
        &mut self,
        engine: &mut Engine,
        index: usize,
        title: &str,
        text: &str,
    ) -> Result<(), EngineError> {
        engine.replace_chapter(index, title, text)?;
        self.content_changed(engine)
    }

    /// 尾部追加一章。只影响列尾，已挂载的像素不用作废。
    pub fn append_chapter(
        &mut self,
        engine: &mut Engine,
        title: &str,
        text: &str,
    ) -> Result<usize, EngineError> {
        engine.append_chapter(title, text)
    }

    /// 宿主滚动到列坐标 `offset`。列不够长时会补齐，随后 `frame.offset`
    /// 是实际可用的位置。
    pub fn scroll_to_offset(
        &mut self,
        engine: &mut Engine,
        offset: f32,
    ) -> Result<(), EngineError> {
        self.ensure_open(engine)?;
        self.offset = if offset.is_finite() { offset } else { 0.0 };
        self.ensure(engine)?;
        self.clamp_offset();
        Ok(())
    }

    /// 手势增量（点）。向下为正。
    pub fn scroll_by(&mut self, engine: &mut Engine, dy: f32) -> Result<(), EngineError> {
        let next = self.offset + if dy.is_finite() { dy } else { 0.0 };
        self.scroll_to_offset(engine, next)
    }

    /// 画这一帧。`offset`、`content_height` 和瓦片都来自同一列，扩列时
    /// `offset` 可能比上一次大，宿主以返回值为准。
    pub fn frame(&mut self, engine: &mut Engine) -> Result<Frame, EngineError> {
        self.frame_with(engine, FrameOptions::default())
    }

    /// 画一帧给另一个位置看：宿主用它把手指还没走到的块先画进缓存。
    /// 当前位置不动（结束后 `offset()` 还是原来的坐标）；为画到 `offset`
    /// 可能往后挂章，列因此变长，也可能往前挂章——那时列顶下移，当前
    /// 位置跟着下移同样多，屏幕上的字不动，宿主用 `offset()` 的差值
    /// 校正滚动坐标。
    pub fn frame_at(
        &mut self,
        engine: &mut Engine,
        offset: f32,
        options: FrameOptions,
    ) -> Result<Frame, EngineError> {
        self.sync_begin(engine)?;
        self.ensure_open(engine)?;
        let saved = self.offset;
        // 画这一帧可能往列首挂章；旧列里的所有坐标都会整体下移这些新章的高度。
        let old_first = self.column.first().map(|span| span.spine);
        self.offset = if offset.is_finite() {
            offset.max(0.0)
        } else {
            saved
        };
        let result = self
            .prepare(engine)
            .and_then(|()| self.draw(engine, options));
        // 不管画帧成功与否，都按“旧坐标 + 前面新挂的章高”还原当前位置。
        self.offset = old_first.map_or(saved, |spine| saved + self.column.shift_before(spine));
        self.clamp_offset();
        result
    }

    pub fn frame_with(
        &mut self,
        engine: &mut Engine,
        options: FrameOptions,
    ) -> Result<Frame, EngineError> {
        self.prepare(engine)?;
        self.draw(engine, options)
    }

    /// 画一帧前的准备：begin、开列、按视口补齐上下章、把 `offset` 夹进列内。
    fn prepare(&mut self, engine: &mut Engine) -> Result<(), EngineError> {
        self.sync_begin(engine)?;
        self.ensure_open(engine)?;
        self.ensure(engine)?;
        self.clamp_offset();
        Ok(())
    }

    /// 列已就绪后画这一帧的瓦片。
    fn draw(&mut self, engine: &mut Engine, options: FrameOptions) -> Result<Frame, EngineError> {
        let lo = (self.offset - self.tile_height).max(0.0);
        let hi = self.offset + self.viewport.height + self.tile_height;
        let mut segments = Vec::new();
        for span in &self.column.spans {
            let from = lo.max(span.top) - span.top;
            let to = hi.min(span.top + span.height) - span.top;
            if to <= from + 0.01 {
                continue;
            }
            let mut start = (from / self.tile_height).floor() * self.tile_height;
            while start < to - 0.01 {
                let height = (span.height - start).min(self.tile_height);
                if height > 0.01 {
                    segments.push((span.spine, start, height, span.top + start));
                }
                start += self.tile_height;
            }
        }

        let mut keep = HashSet::new();
        let mut hits = 0u64;
        let mut misses = 0u64;
        let mut tiles = Vec::with_capacity(segments.len());
        for (spine, y, height, top) in segments {
            let key = TileKey {
                spine,
                y_bits: y.to_bits(),
                height_bits: height.to_bits(),
                skip_images: options.skip_images,
            };
            keep.insert(key);
            let bitmap = if let Some(bitmap) = self.tiles.get(key) {
                hits += 1;
                bitmap
            } else {
                misses += 1;
                let bitmap = engine
                    .view_tile_with(
                        ViewPos { spine, y },
                        height,
                        self.scale,
                        self.ink,
                        self.paper,
                        self.bold,
                        WindowOptions {
                            skip_images: options.skip_images,
                            cancel: None,
                        },
                    )?
                    .ok_or_else(|| {
                        EngineError::Render(format!(
                            "tile ({spine}, {y}) produced no bitmap without a cancel"
                        ))
                    })?;
                let bitmap = Arc::new(bitmap);
                self.tiles.insert(key, bitmap.clone());
                bitmap
            };
            tiles.push(FrameTile {
                key: frame_key(self.revision, spine, y, height, options.skip_images),
                spine,
                y,
                top,
                height,
                bitmap,
                skip_images: options.skip_images,
            });
        }
        self.tiles.evict(&keep);
        self.generation += 1;
        Ok(Frame {
            offset: self.offset,
            content_height: self.column.height,
            viewport_height: self.viewport.height,
            tiles,
            generation: self.generation,
            revision: self.revision,
            hits,
            misses,
        })
    }

    fn sync_begin(&mut self, engine: &mut Engine) -> Result<(), EngineError> {
        if !self.begun {
            engine.view_begin(self.viewport, self.style)?;
            self.begun = true;
        }
        Ok(())
    }

    fn open_after_begin(&mut self, engine: &mut Engine, pos: ViewPos) -> Result<(), EngineError> {
        let count = engine.chapter_count();
        if count == 0 {
            return Err(EngineError::NoBook);
        }
        let spine = (pos.spine as usize).min(count - 1) as u32;
        let height = self.exact_height(engine, spine)?;
        if height <= 0.0 {
            return Err(EngineError::Chapter(format!(
                "chapter {spine} has no height"
            )));
        }
        let y = if pos.y.is_finite() { pos.y } else { 0.0 };
        self.column.reset(spine, height);
        self.offset = y.clamp(0.0, height);
        self.ensure(engine)?;
        self.clamp_offset();
        Ok(())
    }

    fn ensure_open(&mut self, engine: &mut Engine) -> Result<(), EngineError> {
        if self.column.spans.is_empty() {
            self.open_spine(engine, 0)?;
        }
        Ok(())
    }

    /// 把列补到能覆盖视口：视口上面至少一屏余量，下面要盖到视口底再加一块瓦片。
    /// 往上挂章时旧内容整体下移，`offset` 同步加上新章高，屏幕上的字不动。
    fn ensure(&mut self, engine: &mut Engine) -> Result<(), EngineError> {
        if self.column.spans.is_empty() {
            return Ok(());
        }
        let viewport_height = self.viewport.height;
        // 每轮至少挂一章；章节总数就是天然上界。
        let bound = engine.chapter_count() + 1;
        for _ in 0..bound {
            let Some(first) = self.column.first() else {
                break;
            };
            if self.offset - first.top >= viewport_height {
                break;
            }
            if !self.mount_prev(engine)? {
                break;
            }
        }
        let need = self.offset + viewport_height + self.tile_height;
        for _ in 0..bound {
            let Some(last) = self.column.last() else {
                break;
            };
            if last.top + last.height >= need {
                break;
            }
            if !self.mount_next(engine)? {
                break;
            }
        }
        Ok(())
    }

    fn mount_prev(&mut self, engine: &mut Engine) -> Result<bool, EngineError> {
        let Some(first) = self.column.first() else {
            return Ok(false);
        };
        if first.spine == 0 {
            return Ok(false);
        }
        let spine = first.spine - 1;
        let height = self.exact_height(engine, spine)?;
        if height <= 0.0 {
            return Ok(false);
        }
        self.column.prepend(spine, height);
        self.offset += height;
        Ok(true)
    }

    fn mount_next(&mut self, engine: &mut Engine) -> Result<bool, EngineError> {
        let Some(last) = self.column.last() else {
            return Ok(false);
        };
        let spine = last.spine + 1;
        if spine as usize >= engine.chapter_count() {
            return Ok(false);
        }
        let height = self.exact_height(engine, spine)?;
        if height <= 0.0 {
            return Ok(false);
        }
        self.column.append(spine, height);
        Ok(true)
    }

    fn exact_height(&mut self, engine: &mut Engine, spine: u32) -> Result<f32, EngineError> {
        let chapter = engine.view_chapter(spine as usize)?;
        if chapter.ok && chapter.height.is_finite() && chapter.height > 0.0 {
            Ok(chapter.height)
        } else {
            Ok(0.0)
        }
    }

    fn clamp_offset(&mut self) {
        let max = (self.column.height - self.viewport.height).max(0.0);
        if self.offset > max {
            self.offset = max;
        }
        if self.offset < 0.0 {
            self.offset = 0.0;
        }
    }
}

/// 像素身份：版本 + 章 + 章内位置 + 高 + 是否只画字。FNV-1a，跨进程稳定。
fn frame_key(revision: u64, spine: u32, y: f32, height: f32, skip_images: bool) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    feed(&revision.to_le_bytes());
    feed(&spine.to_le_bytes());
    feed(&y.to_bits().to_le_bytes());
    feed(&height.to_bits().to_le_bytes());
    feed(&[u8::from(skip_images)]);
    hash
}

fn default_tile_height(viewport: Viewport) -> f32 {
    // 一屏大约三块。手机 800pt 高 → 256pt；小窗按屏高三等分，但不超过 256。
    (viewport.height / 3.0).clamp(128.0, 256.0)
}
