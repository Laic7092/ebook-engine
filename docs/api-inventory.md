# Engine API 盘点（旧入口已删）

> 状态：**当前**。Rust 面 72 个 `Engine` 公开方法；C 面 87 个导出。
> 配套契约见 [host-contract.md](host-contract.md)。

## 这一轮删了什么

旧页 / “上一次排版”入口整组删除，没有兼容包装：

- 排版：`Engine::layout`、`layout_block_window`、`blocks`、`ir`、`spine`、
  `content_height`
- 页：`page_count`、`page`、`pages`、`bitmap`
- 命中 / 位置：`hit`、`anchor_at`、`anchor_range`、`locate`、`locator_at`、
  `locate_locator`、`locator_range`、`block_of_anchor`、`block_at_line`、
  `block_of_locator`
- 选区：`selection`、`view_selection`、`view_selection_locator`
- 其他：`link_at`、`fragment_line`、`resolve_link`、`progress`、`images`、
  `image_full`

C 面同步删除：

- `eb_plain_layout`、`eb_plain_last_spine`
- `eb_plain_page_count` / `_page_info` / `_page_raw` / `_page_bytes`
- `eb_plain_hit` / `_progress` / `_locator_at` / `_locator_range` / `_locate`
- `eb_plain_link_at` / `_fragment_line` / `_resolve_link`
- `eb_plain_select` / `_selection_free`
- `eb_plain_image_count` / `_info` / `_full_write` / `_full_bytes`
- `EbSelection` / `EbSelectionRect`

postcard 面同步删除 `Layout` / `Bitmap` / `Hit` / `AnchorAt` / `Locate` /
`AnchorRange` / `Blocks` / `BlockWindow` / `LinkAt` / `Selection` / `Progress` /
`FragmentLine` / `ResolveLink` / `Pages` 请求及对应响应。

## 替代入口

| 旧问题 | 新入口 |
|---|---|
| 排一章 | `view_chapter(spine)` |
| 页 | `view_page_info(spine, page)`（自带 `count`）、`view_page_at(spine, y)` |
| 页渲染 | `view_bitmap(spine, page, …)`、`view_tile*` |
| 命中 | `view_hit(pos, x, viewport_y)` → `ViewHit { locator, … }` |
| locator | `view_locator(spine, line, byte)`、`view_locate(spine, &locator)` |
| locator 区间 | `view_locator_range(spine, a, b)` |
| 行原文 | `view_line_text(spine, line)` |
| 选区 | `view_select(&a, &b)`（跨章，按 `SelectionSegment` 分段） |
| 链接 | `view_link_at(pos, x, viewport_y)`、`view_resolve_link(spine, href)` |
| 锚点 | `view_anchor(spine, fragment)`、`view_fragment_line(spine, fragment)` |
| 图片 | `view_images(spine)`、`view_image_full(spine, id)` |
| 进度 | `view_chapter_progress(spine, y)`、`view_progress(pos)` |

## 当前分组

| 组 | 数量 | 说明 |
|---|---:|---|
| 书与元数据 | 16 | 打开、章节、目录、封面、错误 |
| 配置 / 诊断 | 9 | limits、store、cache 统计、内存 |
| 字体 | 7 | 注册、重置、face、基准字号 |
| view 会话 | 34 | 高度、位置、页、瓦片、命中、locator、选区、链接、图片 |
| 搜索 | 1 | `search` |
| 渲染 / 资源 | 5 | `view_bitmap`、`view_images`、`view_image_full` 等 |

## 仍然重复 / 下一刀（不是旧入口）

这些问题不是“旧版本”，而是同一语义的多个入口；删除它们要先合并语义：

| 问题 | 现有 | 目标 |
|---|---|---|
| 页查询 | `view_page_count` / `view_page_info` / `view_page_at` | 一个 `page(spine, y)` |
| 渲染 | `view_tile` / `_with` / `_into` / `_view` / `view_bitmap` | 一个 `render(target)` |
| 全书高度 | `view_estimate` / `view_chapters` / `_estimated` / `view_metrics` / `view_total_estimate` | 保留估计 + 实测两条 |
| 位置换算 | `view_normalize` / `_advance` / `_offset` / `_pos_at_offset` | 滚动条相关，按需保留 |

## 规则

- 新加一个公开入口，必须先降级/删除一个；C 导出只能减少。
- 结果不允许依赖“上一次排版的是哪一章”；所有查询显式带 `spine`。
- 只有 `Locator` 可持久化；`ViewPos`、页号、百分比都是 `ViewSpec` 的投影。
