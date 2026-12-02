# 连续滚动：Flow

本文定义连续阅读（Flow）的对外契约。旧的全书 `y`、跨章高度会话与
`scroll_*` API 全部删除，不保留兼容层；排版层是 `Mode::Flow`，reader 入口是
`Engine::layout_flow`。

## 1. 为什么改

旧实现把滚动做成第二套排版系统：

- `ebook-reader` 维护“估计 + 实测”的全书高度表，暴露一个绝对 `y`；
- 章高被 `ceil_to_viewport` 改成视口高的整数倍，`content_height` 与
  `scroll_chapter().height` 不一致；
- `scroll_slice` 在 reader 里找章、排版、光栅化、按行拼图；
- 单章滚动与跨章滚动是两套入口、两套几何。

结果是懒测量会移动已显示内容，章末出现整屏空白，同一块 `y` 的含义随
进程历史变化。根因不是“滚动难做”，而是**位置依赖了还没量出来的高度**。

## 2. 新模型

位置是章内坐标，不是全书坐标：

```rust
pub struct FlowPos {
    pub spine: u32,
    pub y: f32, // 视口顶边在这一章流坐标里的位置
}
```

- 渲染、命中、锚点、书签全部只认 `FlowPos`；
- 全书总高只服务滚动条/进度条，且明确标为**估计**；
- 测量某一章只改变“这一章及之后在估计总高里的占比”，不改变任何已显示
  内容的 `FlowPos`。

### 2.1 规范化

`y` 允许暂时落在 `[0, height)` 之外。引擎在处理前把它折回最近的章：

- `y < 0`：向前走章，`y += height(prev)`；
- `y >= height(spine)`：向后走章，`y -= height(spine)`；
- 书首夹到 `(0, 0)`，书尾夹到 `(last, height(last))`。

规范化只测量相邻章，不依赖前面的估计高度。

### 2.2 一屏由哪些章组成

给定 `(pos, viewport_height)`，从 `pos` 开始向后取：

```
src_top = pos.y; dst_top = 0; remaining = viewport_height
while remaining > 0:
    h = exact_height(spine)
    take = min(h - src_top, remaining)
    if take > 0: segment(spine, src_top, dst_top, take)
    dst_top += take; remaining -= take
    spine += 1; src_top = 0
```

只向后走。需要显示上一章的末尾时，位置本身就在上一章里，不需要反向拼接。
章与章之间默认没有空隙；需要留白时由宿主的容器或显式的 gap 策略处理，
**不再篡改章高**。

## 3. 高度

- 实测高度 = 该章 flow 排版的 `Page.size.h`，一像素不取整；
- 估计高度只用于滚动条：`estimate_height(章节字节数, viewport, style)`；
- `FlowChapter { height, ok, estimated }` 明确告诉宿主这个高度是不是估计值；
- 高度表可以导出/导入，但只影响滚动条与进度，不参与定位。

## 4. 渲染

`ebook-render` 新增：

```rust
pub fn paint_flow_part(
    ir: &LayoutResult,
    page: u32,
    src_top: f32,
    src_height: f32,
    dst_top: f32,
    surface: &mut dyn Surface,
    res: &mut dyn Resources,
    opts: WindowOptions<'_>,
) -> Result<(), RenderError>;
```

它把章内 `[src_top, src_top + src_height)` 画到 surface 的 `dst_top`，
只遍历这个窗口内的 op。`ebook-reader` 只负责“这一屏由哪几段组成”，
不再分配逐章位图、不再按行拷贝。`paint_window` 保留给单章预览。

取消与“先字后图”仍在 `WindowOptions`：`skip_images` 只跳过图片，字形/边框/
链接位置不动，所以同一块可以先画字、再画完整版。

## 5. C ABI

旧 `eb_plain_scroll_*`、`eb_plain_content_height`、`eb_plain_page_slice_*`、
`EbScrollChapter`/`EbScrollLoc`/`EbScrollSliceOptions` 全部删除。
`EbLayoutOptions` 去掉 `scroll` 字段。

新增：

```c
typedef struct EbFlowPos { uint32_t spine; float y; } EbFlowPos;
typedef struct EbFlowChapter {
  int32_t ok; uint32_t spine; float height; int32_t estimated;
} EbFlowChapter;
typedef struct EbFlowHit {
  int32_t ok; uint32_t spine; uint32_t line; uint32_t byte; float y;
} EbFlowHit;

int32_t eb_plain_flow_begin(EbEngine*, const EbLayoutOptions*);
uint32_t eb_plain_flow_chapter_count(EbEngine*);
EbFlowChapter eb_plain_flow_chapter(EbEngine*, uint32_t spine);   // 实测
EbFlowChapter eb_plain_flow_estimate(EbEngine*, uint32_t spine);  // 不排版
float eb_plain_flow_total_estimate(EbEngine*);
EbFlowPos eb_plain_flow_advance(EbEngine*, EbFlowPos, float dy);
EbFlowPos eb_plain_flow_line(EbEngine*, uint32_t spine, uint32_t line);
EbFlowPos eb_plain_flow_anchor(EbEngine*, uint32_t spine, const char* fragment);
EbFlowHit eb_plain_flow_hit(EbEngine*, EbFlowPos, float x, float viewport_y);
float eb_plain_flow_progress(EbEngine*, EbFlowPos);
int32_t eb_plain_flow_tile(EbEngine*, const EbFlowTileOptions*, const char* path);
uint8_t *eb_plain_flow_tile_bytes(EbEngine*, const EbFlowTileOptions*, size_t*);
void eb_plain_flow_cancel(EbEngine*);
int32_t eb_plain_flow_index_write(EbEngine*, const char* path);
int32_t eb_plain_flow_index_read(EbEngine*, const char* path);
```

`EbFlowTileOptions`：

```c
typedef struct EbFlowTileOptions {
  uint32_t size;
  uint32_t version;
  EbFlowPos pos;
  float height;      /* 视口高，点 */
  float scale;       /* 设备像素比 */
  uint32_t ink;      /* 0xRRGGBBAA，0 = 不修正 */
  uint32_t paper;    /* 0 = 白纸 */
  bool bold;
  bool skip_images;  /* 先字后图 */
} EbFlowTileOptions;
```

`eb_plain_flow_begin` 设置 viewport/style，不排版任何章；上下 inset 置 0
（滚动容器的上下留白由宿主负责），左右保留。之后所有 `flow_*` 调用都用
`EbFlowPos`，宿主不再维护全书 `y` 表。

## 6. 不变量

1. 同一个 `(book, viewport, style, font, pos, height)` 两次 `flow_tile`
   逐字节相同。
2. 测量任何一章不改变已显示内容的 `FlowPos`。
3. `flow_window` 的段按 `dst_top` 单调递增，且首尾相接。
4. 段的 `src_y + height <= 章内容高度`。
5. 章间默认 gap = 0；`flow_chapter().height` 是真实内容高度，不是视口倍数。
6. `flow_hit` 返回的 `(spine, line, byte)` 与分页模式同一章的 `hit` 一致。
7. 切换分页/flow 不改变断行：同一章的 `LineBox.src`、`Glyph.ch` 与行宽一致。

## 7. 测试

- `crates/ebook-reader/tests/flow.rs`：位置规范化、跨章窗口、懒测量不移动、
  章高精确、命中/行/锚点、两次绘制逐字节相同。
- `crates/ebook-abi/tests/plain.rs`：C 面结构体与调用序列。
- `crates/ebook-abi/tests/header.rs`：头文件符号、结构体大小、ABI 版本。
- `xtask golden`：`tests/golden/demo-flow.ir` 钉住 `Mode::Flow` 的字节；
  分页/flow 共用同一份断行，像素基线仍由分页 `pixel` 与 reader 的 flow 测试覆盖。
