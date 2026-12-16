# 阅读路径：从排版到一帧像素

这份文档只回答一件事：**分页和滚动各自在哪、拿什么当坐标、谁负责移动什么。**
设计论证见 [design.md](design.md)，宿主接口见 [host-contract.md](host-contract.md)。

## 三套坐标，各管一段

| 坐标 | 含义 | 谁产出 / 持有 | 是否持久化 |
|---|---|---|---|
| 章内流坐标 `ViewPos { spine, y }` | 某一章内容流里的 `y`，与分页无关 | `Engine` | 否（显示用） |
| 列坐标 `offset` | 已挂载章的连续竖列里，视口顶边的位置 | `ViewSession` | 否（显示用） |
| 设备像素 | `点 × scale`，瓦片缓存的真实像素 | `Engine::view_tile_view` | 否 |

另外还有 `Locator { spine, node, offset }`，是原文里的稳定点，**唯一可持久化**的位置。

## 排版层：`ebook-layout`

```
StyledDoc
  ──flow.rs──> Flow(Vec<BlockLayout>)     块级工作集，坐标是章内流坐标
  ──project.rs flatten──> Flat            局部字形下标换成全局
  ──paginate.rs plan──> Plan              页起点（Greedy 或 Optimal DP）
  ──project.rs assemble──> LayoutResult   页 / 行 / op / PageShift
```

- **分页只在 `paginate.rs`**：输入是一串 `Unit { y, h, line, orphans, widows, force, ... }`，
  只关心高度；孤行寡行策略来自 `typography::PageRules`。输出 `Plan`：
  每页从哪个 unit 开始、是否越出版心（`extra`）、是否被 `max_pages` 截断（`cut`）。
- **页只是 op 数组的切片**。`Page.origin` 记录页在流里的起点，渲染时减去它；
  改分页只移动 `origin`，从不改写任何 op 坐标。
- **中文页底齐平**（`flush_bottom`）由 `paginate::flush_scale` 算每页的压缩比例，
  `project::assemble` 写成 `PageShift`；它只负责视觉平移，不改变行归属。
- `Flow` 的每个块自带 items / glyphs / 装饰，glyphs 下标只在块内有效；
  外边距折叠在 `stack.rs`，`flow.rs` 的 `block()` 只看 `(子树, 宽度)`。

## 引擎层：`ebook-reader` 的 `view_*`

`Engine` 持有书、字体、排版缓存和**全书高度索引**（`heights.rs`）。

- 每章高度先有**估计值**（按章节字节数估算，打开即可得），滚到该章才用排版结果
  **实测**替换；前缀和用 O(log n) 更新。滚动条只需估计值，内容定位只认实测值。
- `view_normalize(pos)` 把任意位置折成合法章内位置；`view_advance(pos, dy)` 是手势增量。
  两者共用 `step_back`（往回跨章用实测高度补）和 `step_forward`（往下跨章，
  只要没越过估计高度就不实测）。
- `view_window(pos, height)` 把一屏切成跨章的 `FlowSegment`；
  `view_tile_view(pos, height, ...)` 画这一屏。
  `tile_cache` 在形状不变、位置差整数设备像素时整行搬上一帧的像素，只重画新露出的条带。
- 分页在这里只是查询：`view_page_info` / `view_page_at(spine, y)`。
  宿主翻页就是先取页起点再 `scroll_to_offset`；自由滚动则直接给 `dy`。

## 会话层：`ViewSession`（`session.rs`）

宿主不必自己维护“挂了哪些章”。`ViewSession` 持有：

- `Column`：已挂载的 `Span { spine, top, height }`，按顺序排列，`height` 全是实测值。
- `offset`：视口顶边在列坐标里的位置。
- `TileStore`：按 `(spine, y, height, skip_images)` 复用的 RGBA 帧缓存。

两条操作规则：

1. **补齐**（`ensure`）：视口上方至少留一屏余量，下方盖到视口底再加一块瓦片。
   向上挂章时旧内容整体下移 `h`，`offset` 同步 `+= h`，屏幕上的字不动；
   向下挂章只加在列尾，`offset` 不变。
2. **还原**（`frame_at`）：临时改 `offset` 画一帧再改回来。期间若往列首挂了新章，
   旧坐标整体下移了 `Column::shift_before(旧首章)`，还原时是
   `旧 offset + shift`，不是旧 offset。

帧里每块瓦片带 `key`（换主题/字号/视口/正文才变）与 `bitmap: Arc<Bitmap>`，
同一帧命中缓存时不复制像素。`Frame::offset` 是宿主应当写回滚动容器的值。

## ABI 层：`ebook-abi`

`eb_plain_session_*` 只是 `ViewSession` 的 C 面：空指针 / 错误统一返回 `-1` 并写
`eb_plain_last_error`，帧用 `eb_plain_session_frame_free` 释放，像素指针只活到 free 前。

## 改动地图

| 想改什么 | 先看 |
|---|---|
| 断行、块布局、外边距 | `ebook-layout/src/flow.rs`、`stack.rs` |
| 分页策略、孤行寡行 | `ebook-layout/src/paginate.rs`、`typography.rs` |
| 页投影、齐平平移 | `ebook-layout/src/project.rs` |
| 跨章位置、高度估计 | `ebook-reader/src/engine.rs`、`heights.rs` |
| 挂章、帧缓存、预取 | `ebook-reader/src/session.rs`、`tile_cache.rs` |
| C 接口 | `ebook-abi/src/session.rs` |
