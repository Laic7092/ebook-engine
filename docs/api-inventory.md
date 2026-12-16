# Engine API 盘点（当前）

  状态：**当前**。Rust 面入口在 `crates/ebook-reader/src/engine.rs`；C 面只有
  一套标量导出 `eb_plain_*`（ABI v9）。配套契约见 [host-contract.md](host-contract.md)。

## 本轮删除/合并

- C ABI 的 postcard `Request`/`Response` 面整组删除（`protocol.rs`、`eb_request`、
  `eb_alloc` 以及与标量面重复的 `eb_open` / `eb_close` / `eb_version` /
  `eb_abi_version` / `eb_last_error` / `eb_engine_new_book`）。现在只有
  `eb_plain_*` 一套入口，ABI 版本升到 9。
- 重复的 Engine 入口：`view_chapters_estimated`、`view_metrics`、
  `view_offset`、`view_tile_size`、`view_tile_into`、`ViewMetrics`、
  `Engine::name`、`Engine::source`，以及只被测试用作便捷封装的
  `ViewSession::append_chapter` / `ViewSession::replace_chapter`。
- `ebook-cache` crate 删除：`LayoutCache` 没有调用方；排版输入指纹移进
  `ebook-reader/src/fingerprint.rs`。
- `ebook-search` crate 合并进 `ebook-reader/src/search.rs`（只有 reader 使用）。
- 渲染侧删除未使用的 `ebook_render::stats` 与 `paint_window_with`。

## 当前规则

- 新加一个公开入口，必须先降级/删除一个；C 导出只能减少。
- 结果不允许依赖“上一次排版的是哪一章”；所有查询显式带 `spine`。
- 只有 `Locator` 可持久化；`ViewPos`、页号、百分比都是 `ViewSpec` 的投影。
- 搜索、高度索引等只在 `ebook-reader` 内部实现，wasm/C 面需要时直接复用它。
