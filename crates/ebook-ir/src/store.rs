//! 宿主侧的持久化缝。
//!
//! 内核里所有「算一次、下次还能直接用」的东西（整章 IR、字形位图）都可能是
//! 跨进程/跨会话的缓存，但**内核不做 I/O**：磁盘、IndexedDB、SQLite 都是宿主
//! 的事。这里只定义最小接口：一个 `u64` 键 → 一段不透明字节。
//!
//! 键是怎么算的由内核负责（见 [`namespace`]），宿主不需要理解；宿主只需要保证
//! 「同一个键存进去的字节，读出来一模一样」。缓存没有失效逻辑：键里已经包含
//! 了所有输入（书内容、字体、页宽、策略版本），输入一变键就变，旧条目自然
//! 不会被读到。

use alloc::vec::Vec;

/// `u64` 键 → 不透明字节。实现必须是线程安全的：wasm 单线程，native 上
/// 排版/绘制可能在不同线程里读同一份缓存。
pub trait Store: Send + Sync {
    /// 命中时把值写进 `out` 并返回 `true`。未命中时不要改动 `out`。
    ///
    /// `out` 由调用方复用（`Vec::clear` 后传入），宿主的实现可以直接
    /// `copy_from_slice` 进来，避免每次命中都新建缓冲区。
    fn get(&self, key: u64, out: &mut Vec<u8>) -> bool;

    /// 写入一条。覆盖同键的旧值；失败（磁盘满、配额超限）就当没发生，
    /// 内核不会因为写缓存失败而报错。
    fn put(&self, key: u64, value: &[u8]);
}

/// 不持久化。默认值：所有 `get` 都未命中，`put` 是空操作。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoStore;

impl Store for NoStore {
    fn get(&self, _key: u64, _out: &mut Vec<u8>) -> bool {
        false
    }

    fn put(&self, _key: u64, _value: &[u8]) {}
}

/// 整章排版结果的命名空间。
pub const NS_LAYOUT: u64 = 0x4c41_594f_5554_4952; // "LAYOUTIR"

/// 字形位图的命名空间。
pub const NS_GLYPH: u64 = 0x474c_5950_485f_5231; // "GLYPH_R1"

/// 把「用途」和「输入哈希」拼成一个键。
///
/// 不同用途共用一张表，所以先用一个固定域前缀分开；`value` 是调用方算出的
/// 输入哈希（FNV-1a 即可，这里不需要密码学强度）。
pub fn namespace(ns: u64, value: u64) -> u64 {
    // splitmix64 的终混：把两个 64 位值混成一个，避免 `ns` 只影响高位。
    let mut x = ns ^ value.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
