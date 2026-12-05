//! 滚动帧的脏矩形复用：位置只挪了整数个设备像素时，像素可以整行搬过来，
//! 只把新露出来的那一条交给排版产物去画。
//!
//! 成立的三个前提，缺一不可：
//!
//! 1. **瓦片顶边对齐设备像素**（`flow_tile_with` 已经把 `pos.y` 量化过），
//!    所以两帧之间的位移是整数行，搬过来的像素就是同一些像素。
//! 2. **字形位图不带纵向亚像素相位**（`RasterKey` 把 `dy` 定为 0），所以一个字
//!    在屏幕上的行位置变整数格时，位图一个字节都不变。
//! 3. **绘制是位置的纯函数**：同一份 IR、同一套参数，画在 y 还是 y+n 只差一次
//!    平移。这条由 [`Key`] 保证——视口、样式、字体版本、内容指纹、章的分段
//!    全都进来比过了，不一样就不复用。
//!
//! 只要有一条不成立就退化成整块重画，绝不猜。`tests/tile_reuse.rs` 拿「另一
//! 个没缓存的 `Engine`」当参照，逐字节比对四十帧。

use crate::types::{Limits, Style, Viewport};

/// 一块瓦片的身份。`y_dev` 之外的字段全一样，才谈得上复用。
#[derive(Clone, PartialEq)]
pub(crate) struct Key {
    pub width: u32,
    pub rows: u32,
    pub scale: f32,
    pub ink: u32,
    pub paper: u32,
    pub bold: bool,
    /// 瓦片顶边所在的章。
    pub spine: usize,
    /// 瓦片顶边在设备像素上的下标（`y * scale`，已经量化过）。
    pub y_dev: i64,
    pub viewport: Viewport,
    pub style: Style,
    pub font_rev: u32,
    pub limits: Limits,
    /// 正文内容指纹：流式书每次 append/replace 都会变（见 `Engine::fingerprint`）。
    pub content: u64,
    /// 这一屏由哪几章拼成，以及每一章的起点在流坐标里有多高（`HeightIndex::top`）。
    ///
    /// 记「章的起点」而不是「这一屏被切成几段」：往下滚时切点会跟着窗口动，
    /// 但同一个流坐标永远属于同一章，像素不变。章高从估计变成实测时这里会变，
    /// 于是那一帧老老实实重画。
    pub cuts: Vec<(usize, u32)>,
}

impl Key {
    /// 除了位置以外全都一样？位置差多少行另外算。
    fn same_shape(&self, other: &Self) -> bool {
        self.width == other.width
            && self.rows == other.rows
            && self.scale.to_bits() == other.scale.to_bits()
            && self.ink == other.ink
            && self.paper == other.paper
            && self.bold == other.bold
            && self.spine == other.spine
            && self.viewport == other.viewport
            && self.style == other.style
            && self.font_rev == other.font_rev
            && self.limits == other.limits
            && self.content == other.content
            && cuts_compatible(&self.cuts, &other.cuts)
    }
}

/// 复用计划：缓存里的第 `skip` 行对应新瓦片的第 0 行（可能为负，也可能越过
/// 末行），`paint` 是新瓦片里必须重画的行区间（闭开，最多两段：上下各一段）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Plan {
    pub skip: i64,
    pub paint: [Option<(u32, u32)>; 2],
}

impl Plan {
    /// 一行都不用画：整块都能搬。
    pub fn nothing_to_paint(self) -> bool {
        self.paint.iter().all(Option::is_none)
    }

    /// 要重画的行数。
    #[cfg(test)]
    pub fn dirty_rows(self) -> u64 {
        self.paint
            .iter()
            .flatten()
            .map(|(a, b)| b.saturating_sub(*a) as u64)
            .sum()
    }
}

/// 两帧的「由哪几章拼成」能不能算同一件事。
///
/// 只要共同的那一段一致就行：往下滚时新的一章从**窗口底边之外**进来，它占的
/// 那些行全在待画的那一条里，不会覆盖搬过来的像素；往上滚则相反，旧瓦片里多
/// 出来的那一章的像素整个落在窗口外，本来就不会被搬。反过来说，同一章的高度
/// 从估计变成实测，`top` 就变了，那一段不再相等——这一帧老老实实重画。
fn cuts_compatible(a: &[(usize, u32)], b: &[(usize, u32)]) -> bool {
    // 空列表 = 这一屏一行的字都没有（滚到书尾之后）。两边都空才是同一件事。
    if a.is_empty() || b.is_empty() {
        return a.is_empty() && b.is_empty();
    }
    let shared = a.len().min(b.len());
    a[..shared] == b[..shared]
}

/// 上一次的瓦片和这一次能不能只搬行。不能就返回 `None`（整块重画）。
///
/// 一行都不重合时也返回 `None`：搬零行不如干脆别搬——省下的不是画像素的
/// 钱，是让下面的代码只有一条路。
pub(crate) fn plan(prev: &Key, next: &Key) -> Option<Plan> {
    if !prev.same_shape(next) {
        return None;
    }
    let skip = next.y_dev.checked_sub(prev.y_dev)?;
    let rows = next.rows as i64;
    let first = (-skip).max(0);
    let last = (prev.rows as i64 - skip).min(rows);
    if last <= first {
        return None;
    }
    // 上面缺的（新瓦片的头）和下面缺的（新瓦片的尾）各一段。
    let head = (first > 0).then_some((0, first as u32));
    let tail = (last < rows).then_some((last as u32, next.rows));
    Some(Plan {
        skip,
        paint: [head, tail],
    })
}

/// 只留一块瓦片：滚动是一维的，给一屏留前一块就够了；留多了只会让
/// 「换章/换样式」之后的一堆废像素占着内存。
pub(crate) struct TileCache {
    entry: Option<(Key, Vec<u8>)>,
    hits: u64,
    misses: u64,
}

impl TileCache {
    pub const fn new() -> Self {
        Self {
            entry: None,
            hits: 0,
            misses: 0,
        }
    }

    /// 取出上一块（所有权一起给出去，免得在借用里画图）。
    pub fn take(&mut self) -> Option<(Key, Vec<u8>)> {
        self.entry.take()
    }

    pub fn store(&mut self, key: Key, rgba: Vec<u8>) {
        self.entry = Some((key, rgba));
    }

    pub fn clear(&mut self) {
        self.entry = None;
    }

    pub fn bytes(&self) -> usize {
        self.entry.as_ref().map_or(0, |(_, rgba)| rgba.len())
    }

    pub fn hit(&mut self) {
        self.hits += 1;
    }

    pub fn miss(&mut self) {
        self.misses += 1;
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }
}

/// 把缓存里 `plan.skip` 起的那几行搬进 `dst`。
pub(crate) fn blit(src: &[u8], skip: i64, stride: usize, dst: &mut [u8]) {
    if skip >= 0 {
        let from = skip as usize * stride;
        let n = dst.len().min(src.len().saturating_sub(from));
        if n > 0 {
            dst[..n].copy_from_slice(&src[from..from + n]);
        }
    } else {
        let into = (-skip) as usize * stride;
        let n = dst.len().saturating_sub(into).min(src.len());
        if n > 0 {
            dst[into..into + n].copy_from_slice(&src[..n]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(y_dev: i64, rows: u32) -> Key {
        Key {
            width: 8,
            rows,
            scale: 1.0,
            ink: 0,
            paper: 0,
            bold: false,
            spine: 0,
            y_dev,
            viewport: Viewport::new(8.0, rows as f32),
            style: Style::default(),
            font_rev: 0,
            limits: Limits::default(),
            content: 7,
            cuts: vec![(0, 0), (1, 10_000f32.to_bits())],
        }
    }

    #[test]
    fn scrolling_down_reuses_the_upper_half() {
        let plan = plan(&key(0, 800), &key(400, 800)).expect("reuse");
        assert_eq!(plan.skip, 400);
        // 第一段是「头部缺的」，第二段是「尾部缺的」；往下滚只缺尾部。
        assert_eq!(plan.paint, [None, Some((400, 800))]);
        assert_eq!(plan.dirty_rows(), 400);
    }

    #[test]
    fn scrolling_up_reuses_the_lower_half() {
        let plan = plan(&key(400, 800), &key(100, 800)).expect("reuse");
        assert_eq!(plan.skip, -300);
        assert_eq!(plan.paint, [Some((0, 300)), None]);
    }

    #[test]
    fn a_jump_further_than_the_tile_does_not_reuse() {
        // 一行都不重合：宁可整块重画，也别为了「省」去做一次搬空气。
        assert!(plan(&key(0, 800), &key(801, 800)).is_none());
        assert!(plan(&key(0, 800), &key(-801, 800)).is_none());
    }

    #[test]
    fn same_place_reuses_everything() {
        let plan = plan(&key(0, 800), &key(0, 800)).expect("reuse");
        assert!(plan.nothing_to_paint());
    }

    #[test]
    fn no_overlap_means_no_reuse() {
        assert!(plan(&key(0, 800), &key(800, 800)).is_none());
        assert!(plan(&key(0, 800), &key(900, 800)).is_none());
    }

    #[test]
    fn any_other_difference_means_no_reuse() {
        let base = key(0, 800);
        let mut next = key(400, 800);
        next.content = 8;
        assert!(plan(&base, &next).is_none());
        let mut next = key(400, 800);
        next.scale = 2.0;
        assert!(plan(&base, &next).is_none());
        let mut next = key(400, 800);
        next.style = Style {
            font_scale: 1.1,
            ..Style::default()
        };
        assert!(plan(&base, &next).is_none());
        let mut next = key(400, 800);
        next.cuts[1].1 = 9_000f32.to_bits();
        assert!(plan(&base, &next).is_none());
        let mut next = key(400, 800);
        next.spine = 1;
        assert!(plan(&base, &next).is_none());
    }

    #[test]
    fn blit_moves_rows_and_leaves_the_rest_alone() {
        let stride = 4;
        // 8 行 × 4 字节，每行填自己的行号。
        let src: Vec<u8> = (0..8u8).flat_map(|row| [row * 10; 4]).collect();
        // skip = 2：缓存第 2 行 → 目标第 0 行。
        let mut dst = vec![0xffu8; 8 * stride];
        blit(&src, 2, stride, &mut dst);
        // 缓存第 2..8 行搬进目标第 0..6 行，剩下两行不动。
        assert_eq!(&dst[..6 * stride], &src[2 * stride..]);
        assert!(dst[6 * stride..].iter().all(|byte| *byte == 0xff));
        // skip = -2：缓存第 0 行 → 目标第 2 行。
        let mut dst = vec![0xffu8; 8 * stride];
        blit(&src, -2, stride, &mut dst);
        assert!(dst[..2 * stride].iter().all(|byte| *byte == 0xff));
        assert_eq!(&dst[2 * stride..8 * stride], &src[..6 * stride]);
    }
}
