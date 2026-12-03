//! 可选的阶段计时（`perf` feature）。
//!
//! 关闭时 [`scope`] 内联成空操作，调用点不需要 `cfg`，也不引 `std`。
//! 打开后按**线程**累加：bench 用 `reset()` / `take()` 读一段区间，
//! 跨线程排版（`layout_parallel`）只会统计调用线程，这一点是刻意的——
//! 多线程下墙钟本来就不能直接相加。
//!
//! 只在本地/CI 的性能构建里打开，wasm 与发布产物不进这段代码。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// `flow::flow` 整体（块布局 + 断行 + 整形）。
    Flow,
    /// 整形（`shape_chars`），嵌套在 `Flow` 里，读的时候要减掉。
    Shape,
    /// 把行映射成分页单元。
    Units,
    /// 页计划（`paginate::plan` / `plan_flow`）。
    Paginate,
    /// 组装 IR（页、op、行）。
    Assemble,
    /// 画字形（含光栅与合成）。
    Glyph,
    /// 画矩形/边框。
    Rect,
    /// 画图片（含按需解码）。
    Image,
}

impl Phase {
    pub const ALL: [Phase; 8] = [
        Phase::Flow,
        Phase::Shape,
        Phase::Units,
        Phase::Paginate,
        Phase::Assemble,
        Phase::Glyph,
        Phase::Rect,
        Phase::Image,
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub fn name(self) -> &'static str {
        match self {
            Phase::Flow => "flow",
            Phase::Shape => "shape",
            Phase::Units => "units",
            Phase::Paginate => "paginate",
            Phase::Assemble => "assemble",
            Phase::Glyph => "glyph",
            Phase::Rect => "rect",
            Phase::Image => "image",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

#[cfg(feature = "perf")]
mod imp {
    use super::Phase;
    use std::cell::Cell;
    use std::thread_local;
    use std::time::Instant;

    thread_local! {
        static ON: Cell<bool> = const { Cell::new(false) };
        static NS: [Cell<u64>; Phase::COUNT] = std::array::from_fn(|_| Cell::new(0));
    }

    pub fn enable() {
        ON.with(|on| on.set(true));
    }

    pub fn disable() {
        ON.with(|on| on.set(false));
    }

    pub fn reset() {
        NS.with(|slots| {
            for slot in slots {
                slot.set(0);
            }
        });
    }

    /// 读走并清零当前线程的累加值。
    pub fn take() -> [u64; Phase::COUNT] {
        NS.with(|slots| {
            let mut out = [0u64; Phase::COUNT];
            for (index, slot) in slots.iter().enumerate() {
                out[index] = slot.get();
                slot.set(0);
            }
            out
        })
    }

    pub struct Timer {
        phase: usize,
        start: Option<Instant>,
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            let Some(start) = self.start else {
                return;
            };
            let ns = start.elapsed().as_nanos() as u64;
            NS.with(|slots| {
                let slot = &slots[self.phase];
                slot.set(slot.get().saturating_add(ns));
            });
        }
    }

    #[inline(always)]
    pub fn scope(phase: Phase) -> Timer {
        if !ON.with(Cell::get) {
            return Timer {
                phase: phase.index(),
                start: None,
            };
        }
        Timer {
            phase: phase.index(),
            start: Some(Instant::now()),
        }
    }
}

#[cfg(not(feature = "perf"))]
mod imp {
    use super::Phase;

    /// 关闭 feature 时的空计时器：ZST、没有 `Drop`，调用点写法与打开时一致。
    pub struct Timer;

    pub fn enable() {}
    pub fn disable() {}
    pub fn reset() {}
    pub fn take() -> [u64; Phase::COUNT] {
        [0; Phase::COUNT]
    }
    #[inline(always)]
    pub fn scope(_phase: Phase) -> Timer {
        Timer
    }
}

pub use imp::{disable, enable, reset, scope, take, Timer};
