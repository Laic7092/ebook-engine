//! 计数分配器：bench 期间统计堆分配次数、总字节与峰值。
//!
//! 跨平台（桌面 / WSL / macOS / Windows），只依赖 `std::alloc`。不开采样时
//! 每条路径只多一次 relaxed 原子读，正常命令不受影响。

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};

pub struct Counting;

static ON: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

#[derive(Clone, Copy, Debug, Default)]
pub struct AllocStats {
    /// 分配（含 realloc 增长）次数。
    pub allocs: u64,
    /// 累计申请字节（含 realloc 的增长部分）。
    pub bytes: u64,
    /// 相对采样起点的峰值净存活字节。
    pub peak: u64,
}

/// 采样区间。构造时记录起点，`stop` 时换算成相对峰值。
pub struct Scope {
    base: i64,
}

impl Scope {
    pub fn start() -> Self {
        let base = LIVE.load(Relaxed);
        ALLOCS.store(0, Relaxed);
        BYTES.store(0, Relaxed);
        PEAK.store(base, Relaxed);
        ON.store(true, Relaxed);
        Self { base }
    }

    pub fn stop(self) -> AllocStats {
        ON.store(false, Relaxed);
        let peak = PEAK.load(Relaxed).saturating_sub(self.base) as u64;
        AllocStats {
            allocs: ALLOCS.load(Relaxed),
            bytes: BYTES.load(Relaxed),
            peak,
        }
    }
}

unsafe fn note_alloc(size: usize) {
    ALLOCS.fetch_add(1, Relaxed);
    BYTES.fetch_add(size as u64, Relaxed);
    let live = LIVE.fetch_add(size as i64, Relaxed) + size as i64;
    PEAK.fetch_max(live, Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc(layout);
        if !ptr.is_null() && ON.load(Relaxed) {
            note_alloc(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc_zeroed(layout);
        if !ptr.is_null() && ON.load(Relaxed) {
            note_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
        if ON.load(Relaxed) {
            LIVE.fetch_sub(layout.size() as i64, Relaxed);
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let out = System.realloc(ptr, layout, new_size);
        if !out.is_null() && ON.load(Relaxed) {
            if new_size >= layout.size() {
                note_alloc(new_size - layout.size());
            } else {
                LIVE.fetch_sub((layout.size() - new_size) as i64, Relaxed);
            }
        }
        out
    }
}
