# Changelog

本项目遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)。

## [0.15.1] - 2026-12-11

**预取：宿主不必停在原地等下一屏。** 只加一个入口，ABI 仍是 v8。

### Added

- `ViewSession::frame_at` 与 C ABI `eb_plain_session_frame_at`：画一眼
  `offset` 处的帧而不动会话的位置，宿主用它把手指还没走到的块预取进
  缓存（走到时那一帧全是命中）。为画到那个位置而挂上的章、量出的高度
  和其它帧一样；挂了前面的章时，会话的位置同步下移同样多，屏幕上的字
  不动。

## [0.15.0] - 2026-12-11

**阅读窗口（列 + 帧）进入引擎。** `ViewSession` 把“挂哪些章、章顶、列高、
`(spine, y)` 位置、扩列偏移、像素帧缓存”从宿主搬进 `ebook-reader`；宿主只剩
视口、滚动位置、手势和外壳。分页和滚动仍然共用同一套排版，ABI 仍是 v8，
只做加法。

### Added

- `ebook_reader::ViewSession`：列（`Span` / 挂载窗口 / 总高）、`TileStore`
  （按 `key` 复用的 RGBA 帧缓存）、`Frame` / `FrameTile`，以及
  `open` / `scroll_to_offset` / `scroll_by` / `frame` / `frame_with` /
  `set_view` / `set_theme` / `set_scale` / `set_tile_height` /
  `content_changed` / `replace_chapter`。
- C ABI `eb_plain_session_new/free/open/scroll_to/scroll_by/set_view/set_theme/
  set_scale/set_tile_height/set_cache_limit/position/offset/content_height/
  viewport_height/chapter_top/chapter_height/last_spine/content_changed`，
  以及 `eb_plain_session_frame` / `_frame_free` 和 `EbSessionTile` /
  `EbSessionFrame`。帧里的像素只在 free 前有效，宿主自己拷走。
- `eb_plain_view_page_size`：一页的设备像素尺寸（含四边距）；配合已有的
  `eb_plain_view_page_into`，宿主不用再猜页宽高。

### Changed

- 一页的 RGBA 可以直接写进调用方缓冲（`eb_plain_view_page_into`），不必先
  落成 `.eqp` 文件；旧的 `eb_plain_view_tile*` / 文件入口保留给 CLI 和
  基准，不是阅读器的第二条路。

## [0.14.2] - 2026-12-08

**排版工作集改成块级，顺手修掉中文页尾缺行。** 对外的 IR、ABI 与分页结果
逐字节不变；变的是引擎内部“一块怎么排、怎么投影成 wire”的边界。

### Changed

- `Flow` 从“整章 items/glyphs”改成 `Vec<BlockLayout>`：每个块自带 items、
  glyphs、装饰，坐标相对自己的 `rect.y`，字形 `Span` 只在块内有效。
  `LayoutResult` 降级为投影产物，由 `project::flatten` / `assemble` 生成。
- 相邻外边距折叠从 `block()` 外提到 `stack` 模块：`stack::Edges` 只读样式
  与树，就能算出子树贡献的上下外边距和“空块穿透”。`block()` 不再接收
  上一个兄弟的 margin，只依赖 `(子树, 宽度)`，为块级缓存/窗口排版留出接口。
- gzip 预算 720 → 724 KiB：模块边界不再内联，多 0.4 KB。

### Fixed

- 中文档案的页底齐平（`Page.shifts`）把最后一行推过下一页起点时，该行在
  本页因“平移后基线越过页底”被跳过、在下一页又因“未平移基线在页顶之前”
  被跳过，整行消失。渲染器现在用**未平移**基线判断页归属，平移只负责视觉
  位置；新增 `paint::tests::flush_shift_does_not_drop_the_last_line_of_a_page`。
- web 的 `CACHE_NAME` 升到 `ebook-v19`，避免 wasm 重建后仍命中旧缓存；
  `web/build.sh` 在缺 `web/cjk.woff2` 时直接警告——没有内嵌字体的中文书
  会整页留白。

## [0.14.1] - 2026-12-06

**修好三处“引擎已经知道位置，宿主却拿不到”的地方。** 只新增一个 C ABI 函数，
`repr(C)` 结构和 `EB_ABI_VERSION`（仍是 8）都没变。

### Added

- C ABI `eb_plain_view_fragment_line`：`#fragment` 直接取行号，宿主不必再用
  锚点 y 做一次命中来猜行。

### Fixed

- 分页绘制以下一页页顶为界：提前结束的页不再把下一页的文字画进自己的空白，
  页尾不会出现重复内容。
- 空的行内锚点（`<a id="n1"></a>`）在段尾时落到下一段第一行，不再停在脚注
  引用那一行；块与块之间的空白文本节点不再被当成落点。
- 带字的行内锚点（`<a id="noteref_1">[1]</a>`）按原文绝对偏移找到所在行，
  反向脚注链接不再返回 `-1` 或落到相邻行。

## [0.14.0] - 2026-12-06

**删掉旧入口，ABI 直接升 v8。** 不保留兼容包装：宿主必须按新头文件重编。

### Removed

- Engine 的旧页 / `last` 入口：`layout`、`layout_block_window`、`blocks`、
  `ir`、`spine`、`content_height`、`page_count`、`page`、`pages`、`bitmap`、
  `hit`、`anchor_at`、`anchor_range`、`locate`、`locator_at`、
  `locate_locator`、`locator_range`、`block_of_*`、`link_at`、`selection`、
  `view_selection`、`view_selection_locator`、`progress`、`fragment_line`、
  `resolve_link`、`images`、`image_full`。
- C ABI：`eb_plain_layout`、`eb_plain_last_spine`、`eb_plain_page_*`、
  `eb_plain_hit/progress/locator_*/locate/link_at/select/selection_free/
  fragment_line/resolve_link`、`eb_plain_image_*`，以及 `EbSelection` /
  `EbSelectionRect`。
- postcard 面：`Layout` / `Bitmap` / `Hit` / `AnchorAt` / `Locate` /
  `AnchorRange` / `Blocks` / `BlockWindow` / `LinkAt` / `Selection` /
  `Progress` / `FragmentLine` / `ResolveLink` / `Pages` 请求与响应。
- wasm 面：旧的 `eb_page_bitmap` / `eb_layout` / `eb_page_meta` /
  `eb_hit` / `eb_selection` / `eb_progress` / `eb_fragment_line` /
  `eb_resolve_link` / `eb_content_height` 导出。

### Added

- `Engine::view_images(spine)` / `view_image_full(spine, id)`。
- `Engine::view_resolve_link(spine, href)`。
- `Engine::view_fragment_line(spine, fragment)`。
- C ABI：`eb_plain_view_image_*`、`eb_plain_view_resolve_link`。
- `EB_ABI_VERSION` / `eb_abi_version()` = 8。

### Changed

- 旧入口的测试改成 view 会话测试；`blocks` / 旧页 / 旧 locator 测试删除。

## [0.13.3] - 2026-12-06

**把宿主还在自己算的几何收回引擎。** 只做加法与内部重构：没有删导出、没有
改既有 `repr(C)` 结构，`EB_ABI_VERSION` 仍是 6。

### Added

- `eb_plain_view_fingerprint(engine)`：这次 view 的排版输入指纹（字号/行距/
  字距/词距/对齐/禁则/档案、视口宽高、四边距、字体集合含内容摘要）。同输入
  同串，任一输入变了串就变；宿主可以直接拼进页/带子的文件名。
- `eb_plain_view_page_at(engine, spine, y)`：章内流坐标 → 页下标。`y < 0`
  当 0，`y >= 章高` 当最后一页，`y == page.start` 属于该页，无章返回
  `UINT32_MAX`。宿主不再维护 `pageStarts` 或自己线性扫页。
- `eb_plain_view_chapter_progress(engine, spine, y)`：章内进度 0..1，只依赖
  这一章的排版；别的章量没量、量得准不准都不影响。它只用于显示，不是
  可持久化位置（排版/字号/边距一变就变）；持久化仍用 locator。
- `eb_plain_view_selection_locator(engine, spine, a, b)`：两个引擎产出的
  `spine:node:offset` locator 直接做选区，矩形仍是章内流坐标。解析失败返回
  NULL 并设置 `eb_plain_last_error`。
- 页、选区、链接查询改为按 `spine` 取/建排版，不再先 `view_chapter` 聚焦
  再读 `last`。`view_chapter` 仍会量这一章并把它设为当前章（现有宿主依赖
  这个副作用），但其它按 `spine` 命名的入口不再依赖「上次排了哪章」。
- `eb_plain_view_prefetch` 的头文件注释写清了用途与返回码，并补了测试。

### Changed

- `eb_plain_view_progress` 明确为**全书估计值**（依赖未量章的估计高度），
  只给总进度条/滚动条；章内刻度用 `eb_plain_view_chapter_progress`。
- `eb_plain_view_begin` 的约定写死为「整框 + 四边距」：`width`/`height` 是
  完整视口，`top`/`right`/`bottom`/`left` 是四边距，引擎自己扣掉上下边距。
  宿主不要再先把高度减掉再把 `top`/`bottom` 传 0。
- 0.13.3 撤回了「marks 进入 tile/page 绘制」的改动：内容位图（L0）仍然只有
  文字、图片和链接下划线；笔记/搜索/选区标记（L1/L2）继续由宿主叠加。
  `EbViewTileOptions` 和页面位图入口没有新增字段。

### 宿主现在可以删掉

- `layoutTag()` / `fileTag()` 里手写的字号、行距、边距、字距、词距、对齐、
  文本政策、档案和字体键：改用 `eb_plain_view_fingerprint` 拼文件名。
- `pageStarts` 数组、`pageStartsOf()` 与 `pageAt()` 线性扫：改用
  `eb_plain_view_page_at(engine, spine, y)`。
- 滚动/分页里自己算的 `local / chapterHeight` 显示刻度：改用
  `eb_plain_view_chapter_progress(engine, spine, y)`；保存位置仍存 locator。
- 笔记/搜索/选区里自己拆 `spine:node:byte`、调 `locate` 再调 `viewSelect`
  的那一段：改用 `eb_plain_view_selection_locator(engine, spine, a, b)`。
- 页/带子绘制前为了拿到正确章而做的 `view_chapter` 预热：页、选区、链接
  入口已经按 `spine` 自己取/建排版。
- 保留 `FlowMark` 与页/带子两套 `highlightsFor`：本次**没有**把用户标记
  并入内容位图，裁剪/上色/alpha 混合仍在宿主做。

## [0.13.2] - 2026-12-06

### Fixed

- `eb_plain_view_chapter` 量完一章也把它设为「当前章」。此前「量过」不等于
  「最后排版的那一章」：先量第 1 章，再问第 0 章的页，`page_*` 会按第 1 章
  回答（`eb_plain_view_page_raw(0, page)` 画出的是第 1 章的页）。页、命中、
  链接、选区都以 `view_chapter` 的章为准，宿主不必再自己猜。

## [0.13.1] - 2026-12-06

**标量面补上统一视口的交互。** 0.13.0 的 `view_hit` / `view_link_at` /
`view_selection` 只在 Rust 与 postcard 面，C 宿主无法用同一套章内坐标做
命中、链接和选区，只好退回「最近一次排版的那一章 + 页号」。

### Added

- `eb_plain_view_link_at(engine, pos, x, viewport_y)`：章内一点下的链接。
- `eb_plain_view_selection(engine, spine, a_line, a_byte, b_line, b_byte)`：
  章内两行之间的选区，矩形是章内流坐标（`page` 恒 0）。
- `eb_plain_view_page_count` / `eb_plain_view_page_info`   / `eb_plain_view_page_raw`：按 `(spine, page)` 取页，不依赖
  `eb_plain_last_spine` 的隐式状态。

ABI 仍是 6：只新增函数，没有结构体或符号改名。

## [0.13.0] - 2026-12-06

**统一视口。** 这是破坏性版本：分页与滚动不再有两种排版模型、两套位置、
两套查询 API。

### Changed

- **排版只有一份章内连续流 + 页切点。** `LayoutResult` 增加
  `content_height`、`shifts`、`pages_truncated`；`display.ops` / `runs.lines`
  不再按页切片，`Page` 只保留页顶、行区间、页内位移与页首锚点。
- **删除 `Mode`**（`Paged` / `Flow`）与 `LayoutOptions::mode` /
  `LayoutOptions::flow()`。`layout` / `layout_cached` / `layout_bounded`
  都产出同一份结果。
- **位置统一为 `ViewPos { spine, y }`。** 分页只是把视口吸附到页切点，
  滚动是自由视口；`view_tile` / `view_hit` / `view_link_at` /
  `view_selection` / `view_line` / `view_anchor` / `view_progress` 两者共用。
- **高亮与链接进入滚动模式。** 选区矩形改为章内流坐标；Web 选区层不再按页
  过滤，跨页/滚动高亮走同一条路径。
- **Web 阅读器只有一个 `pos`、一个章节排版、一个进度/保存路径。**
  `web/selection.js` 的回调从 `hit(page,x,y)` / `select(page)` 改为
  `hit(x,y)` / `select(a,b)`；绘制不再接收页号。
- **C ABI 破坏性改名：** `eb_plain_flow_*` → `eb_plain_view_*`，
  `EbFlow*` → `EbView*`，`EB_FLOW_*` → `EB_VIEW_*`，postcard 的
  `Request::Flow*` → `View*`。`EbPageInfo` 增加 `start`（页顶在章内流坐标）。
  `EB_ABI_VERSION` 6，IR 2.0。
- **`FlowCache` → `BreakCache`**：它缓存的始终是断行/整形前段，与分页/滚动无关。

### Removed

- `Engine::layout_flow`、`Engine::flow_*`、`Mode`、`Page.ops`、
  `LayoutOptions::flow()`，以及 Web worker/client 里的 `layout` + `flow*` 双通道。

### Fixed

- 分页视图按「内容属于哪一页」选择 op，不再让下一页第一行的升部/降部穿过
  页底；像素基线与 0.12.0 逐字节一致。
- 前缀覆盖高度只按真正排出的行计算，装饰 op 不会把一份没盖住屏幕的前缀
  伪装成够用。

## [0.12.0] - 2026-12-05

这一版的账都花在同一件事上：**第一次上屏、滚动、重开这三条路**。中文第一次
被当成一等一的基准负载（以前只有英文），因为汉字把光栅和断行的账全放大了。

### Added

- **首屏前缀的持久化**（`Store`）：整章 IR 之外再存一条「排到盖住一屏就收手」
  的记录（实测 50 KB 对 2.9 MB），键里混进这一屏要多高（64 px 分档）、另用
  一个命名空间，与整章记录不可能撞键；值里带着它真正覆盖的高度，盖不住就
  按未命中重排。冷启动「只看首屏」从 **1.35 ms → 0.78 ms**
  （中文 766 → 577 µs），其中整章 IR 解码 750 µs → 22 µs。
- **滚动帧的脏矩形复用**（`Engine` 内部 `tile_cache`）：相邻两帧只差整数个
  设备像素时，把重合的像素整行搬过来，只画新露出来的那一条。40 px 一帧
  **364 → 88 µs（4.1×）**，400 px 一帧 363 → 241 µs（1.5×）。
  新接口：`Engine::tile_cache_stats()`、`Engine::set_tile_reuse(false)`（关掉
  后逐字节相同）、`MemoryUsage::tile_bytes`、`ebook_render::paint_flow_band`
  （同平移量、只收窄 op 选择的分带绘制）。
- **中文基准**：`fixtures/zh_chars.py` 同时生成中文小说与**子集字体**
  （307 KB，含 NOTICE），新增 `meso_zh` / `meso_zh_dense` / `macro_zh` 三组
  用例与 20+ 条预算；`scripts/generate.sh` / `bench.sh` 缺中文素材时提前失败。
- 自写定点扫描线光栅器（`ebook-font/src/raster.rs`）：一遍解码同时给出包围盒
  和设备空间折线、整数量化、每段一次除法、每行两个填充位免边界检查。

### Changed

- **移除 `ab_glyph_rasterizer` 依赖**，字形光栅改由本仓库实现（同一套 font-rs
  斜坡数学，全整数）。19px 汉字 5.3 → **3.5 µs/字**；`meso/zh/paint-cold`
  −20%，`meso/en/paint-cold` −11%，`macro/zh/first-screen` −17%。
  像素与旧实现最大差 2/255（整页均值 0.014）。`RASTER_FORMAT_VERSION` 提到 2，
  宿主缓存的旧字形位图自然失效。
- **cmap 不再展平成排序表**：保留按偏移去重的子表，查询走 read-fonts 的
  `map_codepoint`。700 KB 字体解析 282 → 20 µs（`meso/en/font` −93%）。
- **中文断行的重复工作**：行末挤压/悬挂预算、连字点位置每个段落算一次；
  候选宽度超出上限提前收手；全 LTR 段落跳过 UAX #9 全解析（有等价比对测试）。
  `meso/zh/layout` 2.65 → 2.05 ms，字节不变。
- 不透明墨色不再逐位图建 256 项 LUT；`A8` 量化用「补 0.5 再截断」代替
  libm 的 `roundf`（对非负值逐位相同）。
- 预算闸门从 43 条扩到 **69 条**，全部按归一化值收紧；新增
  `macro/{book,zh}/{scroll-fine,reopen-screen}`。

### Fixed

- **光栅器逐行累积的亚像素漂移**：`x += (step*ddy)>>10` 每行丢掉不到一个亚像素
  的余数，几十行累积成系统性偏移（48px 斜边偏 0.05 px、灰度差 20 级）。
  改成高精度累加、用时才移位，误差回到 1 级以内。
- **字形轮廓解码两遍**：第一遍只为求包围盒。现在一遍同时产出包围盒与折线。
- 首屏前缀与整章 IR 曾经共用一种记录，重开时可能读到一份盖不住窗口的排版；
  现在两种记录、两条键，并在值里带真实覆盖高度。

## [0.11.0] - 2026-12-03

### Added

- **可选阶段计时** `ebook-ir/perf`：layout 拆 `flow` / `shape` / `units` /
  `paginate` / `assemble`，paint 拆 `glyph` / `rect` / `image`。bench 构建默认
  打开，关闭时 `perf::scope` 内联成空操作，wasm 与发布产物不受影响。

### Fixed

- **PNG 解码与图片缩放的热点**（`ebook-format` / `ebook-raster`）：
  - `reconstuct` 按 filter 分支并去掉逐字节边界检查；RGB/灰度/调色板展开改成
    定长块写入。6 MP PNG 从 13.8 → 4.2 ns/px（约 3.3×）。
  - PNG 改成流式解压 + 逐行反滤波：IDAT 分块直接借用输入字节，按目标尺寸
    边解边做区域平均，结果与“完整解码 + 降采样”逐字节一致。6 MP 完整解码
    82.8 → 9.9 ms（13.8 → 1.6 ns/px），缩放解码 100.5 → 31.4 ms，峰值内存
    约 60 MB → 2.7 MB。
  - 双线性采样加不透明快速路径，横向定点坐标按列预计算：缩放绘制
    24 ns/输出像素 → 10 ns（约 2.4×），输出逐字节不变。

### Changed

- **`FormatAdapter::chapter` 不再每章重开 eager EPUB**：章节只需要正文字节，
  改走 `open_lazy`，避免每章重复预读内嵌字体。
- **bench 修正**：`meso/images/total` 之前误用 eager `open`（3.08 → 1.10 ms）；
  `open-eager` 移到独立分组；`asset()` 换成 `asset_owned()`；`micro/raster/miss`
  的清缓存移到计时外（`measure_with_setup`）。
- **性能闸门重做**：`xtask bench` 从 8 个端到端数字改成 micro / meso / macro
  三层，meso 给出阶段占比，新增分位数、计数分配器峰值、`Engine::memory_usage`
  分解与可选 RAPL 能耗。绝对 ns 不再入库，闸门改成同进程校准后的
  `norm` + `scripts/bench_budgets.txt` 预算，本机 A/B 走
  `scripts/bench.sh --save`（`.cache/bench-local.tsv`，不入库）。
- 新增 `[profile.perf]`（`release` + `opt-level = 3`），bench 默认用它；`release`
  仍是 wasm 的体积档。见 [docs/perf.md](docs/perf.md)。

### Removed

- `scripts/bench_baseline.txt`：被归一化预算 +
  `scripts/bench.sh --save` 取代。

## [0.10.1] - 2026-12-02

### Fixed

- **`EB_LAYOUT_OPTIONS_VERSION` 在库里是 1、在头文件里是 2**：从加入文本政策
  与版式档案那次起就漂了。照头文件填 options 的宿主，第一次 `layout` /
  `flow_begin` 就被拒（"layout options 版本或大小不匹配"），而自己的测试全绿
  ——因为测试用的是库里的常量。现在两边一致，并加了一条测试直接读头文件的
  `#define` 来比，避免再漂。
- `eb_plain_flow_begin` 的回值在头文件里没写清：它回的是章节数（`>= 0`），
  不是 0/错误码。照 0/错误码理解的宿主会以为 `flow_begin` 失败，然后拿一张
  空的高度表去算滚动位置。

### Added

- `eb_plain_flow_prefetch(pos, height, scale)`：把一块里的图片解码进缓存而不画，
  回这次真解了几张。宿主的"先字后图"因此可以再往前一步——读者走到之前就把
  图解掉。

## [0.10.0] - 2026-12-02

连续流彻底重写，不保留旧的滚动接口。

旧模型把位置存成全书 `y`，因此必须先有一张“章节 top 表”；为了让短章也占满
一屏，章高又被向上取整。结果是：`content_height` 与 `scroll_chapter().height`
对不上，测量后面的章会让当前屏移动，跨章拼接和命中都在 reader 里维护第二套
坐标。现在位置是 `(spine, y)`，全书总高降级为滚动条估计值。

### Added

- **Web**：浏览器阅读器不再维护自己的 `Backend`/`FontBook`/`LAST`，直接跑
  在 `ebook_reader::Engine` 上；阅读页新增「分页 / 连续滚动」切换，滚轮、
  翻页按钮、目录/搜索/链接锚点与进度条都走同一套 `flow_*` 接口。
- **CLI**：`ebook scroll <file> [--strip N] [--scale F] [--skip-images]`：
  按宿主的用法整本滚一遍（每帧只要新露出的那一条），打印 p50/p95/p99/max。
  它走的是宿主走的同一套 `flow_*` 接口，所以量的是"外部端"的数字。
- **Wasm**：新增 `eb_flow_begin/chapter/total_estimate/progress/tile/hit/
  normalize/advance/pos_at_offset/line/anchor/prefetch`。

### Performance

- **字形光栅缓存的相位量化**：`dx` 量化到 1/2 像素、`dy` 归零。此前每个字形
  按浮点相位入缓存，几乎每行都换一份，命中率只有 13%–16%；量化后整章共用一份，
  几何误差 ≤0.25px，垂直方向不可见。
- **白纸上的字形混合快路径**：目标不透明且无 `tone` 时，掩码与像素走切片迭代
  （边界检查移到循环外），alpha 先算 256 项查表，`tone`/`dst.a` 的判断移出循环。
- **整本实测（dpr3，每帧 16px 瓦片）**：只画字 p50 0.067–0.083ms、p99 0.17–0.22ms；
  连图 p95 0.14–1.53ms。400px 一块的 p50 从 3.43ms 降到 2.36ms。
  剩余尖峰是章边界排版（15–23ms/章）与图首次解码（18–108ms/张），不在绘制路径上。

### Changed (breaking)

- **位置**：`FlowPos { spine, y }`，`y` 是章内坐标。渲染、命中、行/锚点、
  书签都用它；全书总高只给滚动条/progress。
- **排版**：`Mode::Scroll` → `Mode::Flow`，`LayoutOptions::scroll()` →
  `flow()`，`Engine::layout_scroll` → `layout_flow`。章高是真实内容高度，
  删除 `ceil_to_viewport`；短章不再被补到一屏，章间默认无空隙。
- **Reader**：`scroll_*` / `ScrollChapter` / `ScrollLoc` / `content_height` /
  `bitmap_window` 全部删除。新增 `flow_begin` / `flow_chapter` /
  `flow_estimate` / `flow_total_estimate` / `flow_normalize` / `flow_advance` /
  `flow_tile` / `flow_tile_with` / `flow_hit` / `flow_line` / `flow_anchor` /
  `flow_progress` / `flow_prefetch` / `flow_index_export/import`。
- **渲染**：新增 `ebook_render::paint_flow_part`。跨章一屏由 render 逐章画进
  同一张 surface，reader 不再逐章分配位图、按行拷贝。
- **C ABI**：`EB_ABI_VERSION` 4 → 5；`EB_LAYOUT_OPTIONS_VERSION` 1 → 2；
  `EbLayoutOptions` 去掉 `scroll` 字段。`eb_plain_scroll_*`、
  `eb_plain_content_height`、`eb_plain_page_slice_*`、`EbScrollChapter`、
  `EbScrollLoc`、`EbScrollSliceOptions` 删除；新增 `EbFlowPos`、
  `EbFlowChapter`、`EbFlowHit`、`EbFlowTileOptions` 与
  `eb_plain_flow_*`。取消常量改为 `EB_FLOW_CANCELLED`。
- **协议**：postcard 面 `Request::Scroll*` / `Response::Scroll*` 换成
  `Flow*`；新增 `Request::FlowTile`。
- **测试**：`flow.rs` 覆盖跨章瓦片、精确章高、懒测量不移动当前屏、
  同位置逐字节复现、先字后图与取消。

## [0.9.0] - 2026-12-04

滚动的一枚瓦片可以分两次画：先只有字，再补图。

一块带子要等整章排版、一张图整幅解码（手机上几十毫秒）才存在，中间没有
「便宜的第一版」。滑得快的时候，这段时间就是屏幕上的白块 —— 不是缓存没打
中，是根本没有可以先显示的东西。

两个入口补上这一半机器：

- `skip_images`：同一块位置先只画字形（几毫秒），图片留纸色。图和字的位置
  一个都不动，所以这版不是「半张」而是同一张的缺图版，可以直接被完整版替换。
- 取消：宿主每开始画一块就 `eb_plain_scroll_cancel` 一次，正在画的那一块在
  解下一张图之前退出。滑动时新的一块不必排在旧的那块的一整幅图后面 —— 那张
  图已经没人看了。

`EB_ABI_VERSION` 仍是 4（只加了函数），IR 仍是 1.5；`skip_images == false`
且不取消时，输出与 0.8.0 逐字节相同。

### Added

- **`ebook_render::paint_window_with(.., WindowOptions)`** 与
  **`WindowOptions{skip_images, cancel}`**、**`ebook_render::Cancel`**：
  窗口绘制可以只画字，或者在换代之后收工。`paint_window` 就是它的默认参数版
  本，老调用一字不改。
- **`Engine::scroll_slice_with(..)` / `Engine::bitmap_window_with(..)`**：
  `Result<Option<Bitmap>>`，`Ok(None)` 表示半路被取消（宿主不该落盘）。
  老的 `scroll_slice` / `bitmap_window` 保持签名与输出。
- **`eb_plain_scroll_band_raw_ex(engine, .., skip_images, path)`**：先字后图的
  落盘入口，被取消时回 `EB_BAND_CANCELLED`（-3）且不写文件。
- **`eb_plain_scroll_cancel(engine)`**：画面换代，不取引擎锁，可以在锁被画
  带子的握着的时候调。

## [0.8.0] - 2026-12-03

把图片解码从「画带子的那一刻」挪到「读者停下来的那一刻」。

连续滚动时引擎一次只画一块带子，而一块带子里的全屏插图要整幅解码再降采样
（手机上几十毫秒）。宿主滑到那张图的时候，就是它等一次解码的时候 —— 这是
滚动到有图的那一章会卡一下、会先看到白块的来源。`scroll_prefetch` 按同样的
窗口把图解进缓存，不画一个像素：宿主在读者停住时问他下面一两屏，等真的滑到
那里，画带子只剩一次拷贝。

`EB_ABI_VERSION` 仍是 4（只加了函数，已有调用一个字节都没变），IR 仍是 1.5，
既有输出逐字节相同。

### Added

- **`Engine::scroll_prefetch(y, height, scale)`** 与
  **`eb_plain_scroll_prefetch(engine, y, height, scale)`**：预热一块全书流
  坐标窗口里的图片，返回这次真解了几张（缓存里已有的算 0）。窗口判断、裁剪
  与缩放和 `paint_window` 走同一份 op 列表，缓存键因此和真正画的时候对得上。
- **`ebook_render::prefetch_window`**：只走图片的那一遍 op 遍历，裁剪块里的图
  也一起预热（裁剪影响像素，不影响要解哪张图）。

## [0.7.1] - 2026-11-29

正文的墨色修正补上字干生长。`Tone::ink` 只有对比度：半覆盖的边缘被压暗，
但仍是中灰；缩到阅读字号，正文字缘看起来像蒙了一层灰。现在 native 与 wasm
两条渲染路径都用 `Tone::text`（对比度 + `grow = 0.1`），边缘覆盖率抬起来，
中灰像素更少，同样的轮廓更实。

不做线性光混合：它会把对比度抬起来的边缘又拉回去，两者相抵（`layx/raster`
的实测），字反而更淡。

这是像素输出的变化，排版与 ABI 不变：`EB_ABI_VERSION` 仍是 4，IR 仍是 1.5，
页数、行数、字形数、位置都不变；已经缓存的页面位图要重画，宿主侧的像素基线要重取。

### Changed

- **正文墨色改用 `Tone::text`**（native `render_bitmap` 与 wasm `raster`）：
  对比度曲线之外加 0.1 的字干生长。标题、浅色墨、夜间主题同样走这张表；
  浅墨没有对比度，但仍保留生长。

## [0.7.0] - 2026-11-29

把中文排版政策交给宿主：三个开关和版式档案都能由读者选，不再只能听书里
CSS 的。`EB_ABI_VERSION` 3 → 4（`EbLayoutOptions` 尾部加了两个字段，
`EB_LAYOUT_OPTIONS_VERSION` 仍是 1）；IR 结构不变（1.5），默认输出逐字节不变。

### Added

- **`EbLayoutOptions.text_rules`**：标点挤压 / 行末标点悬挂 / 中西文自动间距
  三个开关，每个两位——**跟随原书 / 开 / 关**。「跟随」是默认：`Style::apply`
  在这些位上一个字节都不写，书里 CSS（`text-spacing-trim` 等）原样生效。
  宿主把一个读者设置接到这里，就能让 TXT 书也吃到纸书的标点政策。
- **`EbLayoutOptions.profile`**（0 跟随本书 / 1 通用 / 2 简体中文）与
  **`ebook_layout::Profile` / `LayoutOptions.profile`**：选定版式档案，而不是
  按 `meta.lang` 选。选「中文」与书上写 `lang="zh"` 逐字节等价
  （`crates/ebook-layout/tests/profiles.rs`）；它不改书的 `lang`，`locl` 仍随书，
  所以把一本 `lang="zh"` 的书按「通用」排不会顺手改掉它的字形选择。
- **`Style.text_rules` / `Style.profile`**：阅读器侧的两个入参，`Style::apply`
  负责把三态写进每个节点的 `ComputedStyle.text.rules`。

### Changed

- 滚动章高索引的键加入 `text_rules` 与 `profile`：改了政策或档案，上次量过的
  章高就作废，滚动条不会沿用另一个排版的长度。
- `ebook-layout` 的 `LayoutOptions` 多一个 `profile` 字段（`Default` 是 `None`，
  老的调用点用 `..Default::default()` 不受影响）。

## [0.6.0] - 2026-11-28

中文排版：版式档案、页级/行级动态规划、孤字修复、版面质量报告。`.version` 升到
0.6.0；C ABI 不变（`EB_ABI_VERSION` 仍是 3），IR 结构不变（1.5）。**`generic` 的
IR 字节与 0.5.2 不同**——只有均排把余量摊到哪儿变了，op / 页 / 行 / 字形数都没变。
像素基线没动；缓存和按 IR 字节做的比对要重新取一次。

### Added

- **版式档案（typography profile）**：语言知识从排版机制里抽出来，变成
  `crates/ebook-layout/src/typography.rs` 里的 `&'static` 表，按
  `StyledDoc.meta.lang` / 元素 `lang` 属性选。现在两份：`generic`（零语言假设，
  除均排分配外与旧行为一致）与 `zh-hans`（简体中文）。新增一门语言只加一张表，
  不改 `flow.rs` / `paginate.rs` / `punct.rs`。
- **页尾孤行按 CLREQ §7.1.2 的优先级处理**：简中档案的第一选择是“把孤行挪到
  上一页、使其突出版心”，而不是回撤内容、在页尾留白。突出版心的页只把
  自己的 `Page.size.h` 加高被推出的那几行（≤ 1 行），行仍然都在页盒内。
- **孤字处理**（简中档案）：段落末行只剩一个字（或一个字加标点）时，先试
  「往下挪一整块」——从最近的**合法断点**往回找，挪下来的常常是「字 + 标点」两个
  字（只挪一个字会被行首避头尾挡住，于是什么都不做）。挪不动就走「压行」：把整个
  末行收进上一行，靠字缝的收紧容量腾位置。上一行重新**均排**。
  《光之子》：不修 213 个孤字 → 修完 0 个；留出书 `book01` 3 → 1、`book03` 0 → 0。
- **行内压缩容量 + 行级 DP**（简中档案，`LineRules`）：
  - 行内每一处缝隙一张 `StretchSlot` 表，同时服务拉伸（均排）和收缩：中文每道字缝
    最多收 0.05em、词距 0.1em，`generic` 是 0（不压）。`shrink_line` 按每处的容量
    等比例收紧，收完一行正好齐平。
  - 整段一起挑断点（Knuth–Plass）：代价 = `(10 + badness)² + 断字² + 孤字`，
    `badness = 100·ratio³`。窗口按「自然宽度超过版心 1.5 倍」截断。
  - **实测：中文正文上 DP 与贪心等价**（《光之子》1434 页 / 28922 行 / 孤行 2 /
    孤字 0，两个算法完全一致）——均排把每行的"差多少"分摊到三四十道字缝里，看不见
    了，于是所有行的 badness 都趋近 0。收益在西文和混排上：41KB 重排英文上
    `Optimal` 把拉伸 p95 从 4.43em 压到 3.95em，页数行数不变。所以 `zh-hans` 开着、
    `generic` 关着（golden 与像素基线不变）。
- **页级动态规划分页**（简中档案，`PageRules::plan = Optimal`）：贪心分页只看
  得到当前一页，修完页尾把空洞推给下一页，在真书上越改越乱。现在把「一段单元
  算一页」看成一条边、边上记代价，求 0→n 的最短路径，一次定完全书切点。代价项
  （页底留白、突出版心、跨页孤寡、劈段、`break-inside: avoid`）是
  `PageCost::ZH` 一张表，不是散落在代码里的 `if`。《光之子》实测：比贪心少
  19 页、少 449 行页底空白，寡行 0 → 2。`generic` 仍走贪心，golden 与像素
  基线不变。
- **页底齐平**（简中档案，`PageRules::flush_bottom`）：版心对齐行高会剩下一条
  除不尽的零头（一页小半行），原来只能在"留白"和"硬塞一行"之间二选一。现在
  按 LaTeX `\flushbottom` 的做法把它摊到**这一页的段间距**上：行距不动，段间距
  本来就有弹性。每道缝最多撑 0.1 行（约 3px）、至少两道缝才摊，摊不完就摊不完
  ——上限是按**观感**定的：撑到 30px 翻页时一眼就是「这页怎么这么松」。
  《光之子》实测：页数不变（1434），页底空洞从 600 页 / 598 行降到 99 页 / 200 行
  （放半行时是 1 页 / 102 行，但段间距会被撑到 30px，翻页看着不匀）。
  有背景或边框的页跳过（装饰 op 按块算，跟着字挪会错位）。
- **`xtask orphans <书> [lang]`**：把报表上剩下的孤字一条条列出来（末行、上一行
  宽度、上一行结尾），顺带汇报越出版心的行。报表上只有一个数，要修它得知道「上一行
  退到哪儿、退完还放不放得下」。
- **`xtask render <书> <页号> <出图.bmp> [lang]`**：把某一页真的画成 BMP，
  页号可以写 `worst`（段间距被撑得最开的那页）。有些东西数字说不清——「这页看着
  松不松」只能看。BMP 是因为它不用编解码器，WSL 和 Windows 都能直接打开。
- **版面质量报告**：`cargo run -p xtask -- report [路径…]` 把同一本书按
  `generic` 和 `zh-hans` 各排一遍，并排打印齐平行数、行末缺口/拉伸分位数、
  页底空洞页数与空行数、跨页孤寡、段末孤字数。这是判断一次改动「变好了」的
  依据——golden 只说明「变了」。实现在 `quality` feature 后面（默认关闭，wasm
  不编译），没有字体也能跑。无参数时会加排一本固定种子的 3.7 万字合成长书，
  否则 fixture 太短，那些列恒为 0；有参数时自动挑**文本最长的那章**（真书的第
  0 章常常只是封面）。TXT 解出来大半是 U+FFFD 时会当场警告：TXT 入口只认
  UTF-8，GBK 书要先转码，否则量到的全是乱码上的数字。
- **行末标点挤压与均排**（简中档案）：全角标点落在行末时压到半宽（CLREQ §6.3.2.3
  / GB/T 15834—2011 5.1.10），于是那一行刚好齐平，而不是把标点和它前面的字一起
  推到下一行；中文正文在没有显式 `text-align` 时默认**两端对齐**，余量按
  CLREQ §6.2.2.4 分档：西文词距（每处 ≤ 半个字宽）→ 字间隙均摊。
- **版心对齐行高**（简中档案）：版心高度取正文行高的整数倍，余数沉到页脚，
  内容不会跨过最后一条格线。`Page.size.h` 不变（宿主的位图/坐标不动），只是
  最后那截不足一行的空间不再放行。行高取“行数最多的那一档”，标题/代码块
  不影响版心。

### Fixed

- **孤字有两个 bug 会让它永远修不掉**：段落以换行结尾时，末行是在换行分支里产出的，
  而孤字修复只挂在「文件末尾没换行」那条路上——TXT 的段落几乎都以换行结尾，等于
  全书漏检；标点分类表漏了 `！`（U+FF01）和 `？`（U+FF1F），`……呢！` 这种末行
  于是永远不算孤字（悬挂表里有这两个字，分类表里没有）。
- **均排分档从来没生效过**：`stretch` 表在有词距时只装词距，判断「纯词距行」的条件
  恒成立，第二档是死代码，测试却全绿。改成一张表同时装词距和字缝后它才真的跑起来
  （`generic` 走 `Justify::Flat`，行为与旧输出一致）。
- **质量报告的孤字列会虚高**：`……` 独占一行、一整段只有一个字（「◇」、编号「1」）
  都不是排版落下来的，不该记账。`is_orphan` 的 2 字形分支要求第一个字形是字，
  `is_single_line_para` 排除单行段落（《光之子》generic 426 → 213）。

### Changed

- `punct.rs` 变成纯机制：分类、挤压、悬挂全部查 `&PunctTable`，文件里不再有
  任何具体文字的硬编码。悬挂集合按档案分——简中只含点号类（CLREQ §6.1.3），
  且连续标点不悬挂。
- 分页的孤寡判定修正：原来拿“本页行数”和“前几页行数 + orphans”比，跨三页以上
  的长段落会被整段搬走、在页尾留下十几行空白；现在按
  `orphans ≤ 本页行数` 与 `widows ≤ 下一页行数` 判定，修复手段与顺序来自档案。
- 文档里几处 CLREQ 章节号是旧草案编号（§3.2 / §3.3 在当前 WD 里不存在），
  改成 §6.1.3 / §6.3.2 / §6.3.3 / §7.1.2。

## [0.5.2] - 2026-11-27

wasm 上落盘位图不再 panic，Windows 多一个 mingw 版。C ABI 不变（`EB_ABI_VERSION`
仍是 3）。

### Fixed

- **wasm 上写位图的临时名用了 `std::process::id()`**，那里没有进程号，于是
  `eb_plain_page_raw` 在 wasm 上直接 panic（`no pids on this platform`），整个
  页面随之 trap。临时名现在走 `temp_tag()`：wasm 给 0，别的平台仍是进程号。

### Added

- **`windows-x64-gnu`**：给 mingw-w64 / zig 链接的宿主用的静态库
  （`x86_64-pc-windows-gnu`）。asuka 在 Windows 上的产物走这一套 CRT，
  MSVC 的 `.lib` 混进去是一堆 duplicate symbol。

## [0.5.1] - 2026-11-27

搜索命中的定位修复。C ABI 不变（`EB_ABI_VERSION` 仍是 3），宿主不需要重编。

### Fixed

- **行锚点的字节偏移改成原文的绝对偏移**：`LineBox.anchor.offset` 之前是文本
  节点内的偏移，而 `LineBox.src`、`Locator.offset` 和搜索命中的
  `source_start` 都是整章 `StyledDoc.text` 的绝对字节，两者不一致。结果是
  段落折行时 `locate_locator` 把命中定位到该段的**最后一行**（可能还是另
  一页）；`locator_at` 与 `locate` 因为两头都是节点内偏移而看不出这个错。
  现在行锚点与 `src_start` 用同一个数，搜索命中能落到它真正所在的行。

## [0.5.0] - 2026-11-27

全文搜索。`.version` 升到 0.5.0；C ABI 版本仍为 3，`Request::Search` /
`Response::Search` 追加在枚举末尾，旧请求/响应的 postcard tag 不变。

### Added

- **全文搜索**：新增 `ebook-search`（纯文本索引 + 命中上下文 + 有界章缓存），
  `Engine::search` 扫全书并返回与排版无关的 `LocatorRange`；同章解析失败不
  中断其余章，流式书 `replace_chapter` 只失效被替换的章。
- Web 阅读器新增搜索面板（顶部放大镜 / `F` 或 `/`），结果带章名与高亮上下文，
  点击后排目标章并跳到命中行。
- C ABI postcard 面新增 `Request::Search` → `Response::Search`；wasm 新增
  `eb_search` / `eb_search_locate`。

## [0.4.1] - 2026-11-26

排版与锚点的修复。C ABI 不变（`EB_ABI_VERSION` 仍是 3），宿主不需要重编。

### Fixed

- **百分比高度的图片不再排成 0×0**：容器高度不确定时，图片的 CSS
  `height: 96%` 按 `auto` 处理，退回它自己的固有宽高比。Calibre 做的书
  常给整页彩图写 `height: 96%; width: auto`，此前整章渲染成空白页。
- **空的空内联锚点能定位到行**：`<a id="m1"></a>`（Calibre 的脚注就是
  这种）自己不成行，`fragment_line` 现在按文档顺序取它后面第一个文本
  节点所在的行；块尾没有后续文本时取该块最后一行。此前
  `resolve_link` 能解出 fragment，但行号是 -1，宿主只能翻到章首。

## [0.4.0] - 2026-11-26

C ABI 大改版：`EB_ABI_VERSION` 1 → 3。宿主需要按新头文件重编，旧句柄/旧
`Book` 响应不兼容。

### Changed

- **C ABI 句柄统一为不透明指针**：`eb_open` / `eb_plain_open` 返回
  `EbEngine *`，删掉整数句柄与进程级句柄表；两个面共用同一个句柄。
- **字符串生命周期按句柄隔离**：删掉进程级 64 条环形缓冲，字符串存入句柄自己
  的只增池，`eb_plain_close` 前一直有效；错误串也只增不减，旧指针不会失效。
- **排版参数改成结构体**：`eb_plain_layout` 从 13 个裸参数改为
  `EbLayoutOptions`，`eb_plain_scroll_slice_raw` 从 22 个参数改为
  `EbScrollSliceOptions`；两者都带 `size` + `version`。
- **书目与结构拆开**：postcard 面删掉把元数据、spine、fonts 混在一起的
  `Book`，改成 `Metadata` / `Spine` / `Fonts` 三个独立请求与响应。
- **选区改为快照**：`eb_plain_select` 返回调用方拥有的 `EbSelection *`，
  用完 `eb_plain_selection_free`；不再有“最近一次选区”这种会被覆盖的句柄状态。
- **链接 fragment 直接返回**：`EbLink` 增加 `fragment` 字段，删除
  `eb_plain_resolved_fragment`；句柄上不再保存最近一次链接解析结果。
- **图片缓存按目标像素降采样**：页面只保留缩到显示尺寸的 RGBA，点击查看原图
  走独立的 `Engine::image_full` / `eb_plain_image_full_*`，不污染页面缓存。
- **内存预算收紧**：图片缓存默认 24 MiB（Web 16 MiB），章节 IR 缓存 8 MB，
  字体光栅缓存 8 MiB、整形缓存 4 MiB；新增 `trim_memory` / `memory_usage`
  与 C 面 `eb_plain_trim_memory` / `eb_plain_memory_bytes`。
- `eb_plain_spine` 改名为 `eb_plain_last_spine`，避免和章节数量混淆。

### Added

- **多作者**：内部 `Book.creators` 保留全部 `dc:creator` 的
  `name` / `role` / `file_as`；C 面新增 `eb_plain_creator_count` /
  `eb_plain_creator_at`，postcard 面 `Metadata.creators`。
- **书目打包**：C 面新增 `eb_plain_metadata`（`EbMetadata`），一次取齐
  title / creators / language / publisher / identifier / date / description /
  cover。
- **能力查询**：`eb_plain_capabilities` 与 `EB_CAP_EPUB/TXT/STREAM/IMAGES/FONTS`。
- **图片枚举**：`eb_plain_image_count` / `eb_plain_image_info`，宿主终于能拿到
  `image_id`；`eb_plain_image_full_bytes` 直接返回 EQP1 字节。
- **内存版出图**：新增 `eb_plain_page_bytes` / `eb_plain_page_slice_bytes`，
  不必所有位图都先落盘。
- **零拷贝位图导出**：`RgbaSurface::into_rgba` 替代额外拷贝；`Rgba8` 标成
  `repr(C)`，native / wasm 共享同一份缓冲布局。
- **滚动/章节流**：`eb_plain_scroll_begin` 接收 `EbLayoutOptions`，
  `eb_plain_scroll_slice_raw` 接收 `EbScrollSliceOptions`；
  `eb_plain_new_book` / `_append_chapter` / `_replace_chapter` / `_chapter_rev` /
  `_clear_chapters` 与 postcard 章节流入口。

### Fixed

- 修复 `ebook-cache` 布局指纹漏掉 `spacing_trim` / `hanging_punctuation` /
  `autospacing` / `underline` / 图片来源字段，避免不同排版参数错误命中缓存。
- 封面 MIME / 长度 / 写入共用一次解压结果，不再每次重解。
- `eb_request` 对空指针请求做判空，避免 UB；`eb_plain_select` 对无效句柄不再
  创建全局状态条目。

### Removed

- 整数句柄、全局句柄表、进程级字符串环形缓冲。
- `eb_plain_selection_rect_count` / `_rect` / `_text` / `_start` / `_end`。
- `eb_plain_resolved_fragment`。
- postcard `Request::Book` / `Response::Book` / `Book` 结构体。

## [0.3.1] - 2026-11-25

### Changed

- 用 Rust 1.100.0 重新发布静态库：应用会把它和 legado-engine 0.2.0 一起链接，
  两个引擎的 Rust std 必须来自同一套工具链。没有 API 变化。

### Added

- **稳定位置（Locator）**：`Anchor`（章 + DOM 路径 + 字节偏移）之前只在 IR
  内部；现在 reader/C ABI/postcard 都能用。新增 `AnchorRange`、
  `Locator { spine, node, offset }`、`LocatorRange`，以及
  `anchor_at` / `locate` / `anchor_range` / `locator_at` / `locate_locator` /
  `locator_range` / `block_of_locator`。宿主可持久化书签与标注，换字号/页高
  不失效；C 面用 `eb_plain_locator_at` / `_locator_range` / `_locate`
  （不透明字符串 `spine:node:offset`，区间 `a|b`）。
- **块级排版单元与窗口**：`LayoutResult.blocks: Vec<BlockBox>`（IR 1.5）记录
  每个块节点的矩形、行数、首行锚点与深度。`LayoutOptions::window(from, to)`
  只排指定块区间：窗口外的块直接跳过（不整形、不产 op），坐标归一化到 0；
  `Engine::layout_block_window` + `blocks()` / `block_at_line` /
  `block_of_anchor` 已接线。postcard 面 `Request::BlockWindow` / `Blocks`。
- **TXT 段落锚点唯一**：段落路径 `[i]`、文本节点 `[i, 0]`，`Anchor` 不再
  把“第 i 段”和“第 i 个文本节点”混成同一个路径。

- **全书高度索引（估计 + 实测 + 持久化）**：`scroll_begin` 不再排任何章，只用章节
  字节数 / zip 中央目录大小 + 视口 + 样式给每章一个估计高度；`scroll_chapter`
  只实测该章，Fenwick 前缀和 O(log n) 更新。`scroll_total_height` / `scroll_progress`
  / `scroll_spine_at` / `scroll_slice` 都只依赖当前索引，不再“先量完整本”。
  新增 `scroll_chapters_estimated`、`scroll_metrics`、`scroll_index_export` /
  `scroll_index_import`（键 = 书指纹 + 视口 + 样式 + 字体版本）；`ScrollChapter`
  增加 `estimated`。字体变化只把实测值退回估计值，不再丢弃滚动会话。
- **章节流入口（在线书源）**：`Engine::new_book` / `append_chapter` /
  `replace_chapter` / `chapter_rev` / `clear_chapters`。不传整本字节，章节可随时
  追加/替换；替换只让该章 IR / 高度失效。C 面 `eb_plain_new_book` /
  `_append_chapter` / `_replace_chapter` / `_chapter_rev` / `_clear_chapters` +
  `eb_plain_scroll_index_write` / `_read`；postcard 面 `Request::AppendChapter`
  等；`eb_engine_new_book`。
- **按需资源**：`EpubReader::open_lazy` / `font_bytes`（内嵌字体只留元数据）、
  `asset_owned`（图片字节读后即丢，不再永久 `OnceCell`）、`ZipArchive::read_prefix`
  （图片尺寸/MIME 只解压前缀）、单图 2000 万像素上限。Web 端也切到惰性字体与
  拥有字节的资产读取。

- **排版前段缓存（`Layout::layout_cached` + `FlowCache`）**：把「盒树 + 断行 +
  整形」与「分页 + 组装」切成两级。前段的键只含调用方版本号、可用宽度、行数
  预算，**刻意不含页高与 `Mode`**——分页依赖页高，断行只依赖宽度。`Engine` 已
  接线（`(spine, style, font_rev)` 递增 `flow_rev`），所以手机地址栏收起、旋屏、
  分页 ↔ 滚动切模这些「同宽不同高」的重排不再重跑断行：`en.epub` 一章
  `0.855 ms → 0.132 ms`。硬约束是「缓存只省时间、不改输出」：带缓存的 IR 与不带
  缓存逐字节相同（`crates/ebook-layout/tests/flow_cache.rs`、
  `crates/ebook-reader/tests/flow_cache.rs`），换宽度 / 换字号 / 换行数预算 /
  改 `rev` 都必须不命中。
- **`Surface::finish()`**：一页或一次 `paint_window` 画完后的收尾点，默认空实现；
  `paint` / `paint_window` 在返回前调用一次，`ScaledSurface` 会穿到内层后端。
- **同色字形批处理（`RgbaSurface::set_glyph_batching`，默认关闭）**：同色字形先
  累积成 1 字节/像素覆盖率，换色或遇非字形 op 时一次合成；重叠取 `max`，因此
  结果与绘制顺序无关（这是按瓦片/按任务并行光栅、以及以后换 GPU 后端的前提）。
  默认关闭是测量结论：正文的墨稀疏且几乎不重叠，批处理多一遍目标缓冲往返，
  `480x640` 整页从 `0.49 ms` 变成 `0.64 ms`。两种模式的语义都有测试锁定。
- **连续滚动会话（跨章）**：`Engine::scroll_begin` 之后全部用全书流坐标，
  章节起点（`scroll_chapter` / `scroll_chapters`）、总高（`scroll_total_height`）、
  y → 章（`scroll_spine_at`）、跨章可见带（`scroll_slice`，章缝不错行）、
  跨章命中（`scroll_hit`）、行/锚点 → y（`scroll_line_y` / `scroll_anchor_y`）、
  进度（`scroll_progress`）。高度是懒量的，一章排不出来按 0 高记、不拖累后面的章；
  章节 IR 有 4 章 LRU。宿主不再维护“章节 top 表 / 切片命名 / 按章调度排版”。
  C ABI：`eb_plain_scroll_*`（含 `_band_raw` 落盘与 `_band_bytes` 内存瓦片），
  协议面 `Request::Scroll*`（tag 追加在末尾，老 tag 不变）。新增 `EbScrollChapter` /
  `EbScrollLoc`（`eb_struct_size` kind 5/6）。
- **滚动只画窗口里的 op**：`paint_window` 按 `Surface::scale()` 把 surface 高换算
  成流坐标，窗口外的字形连光栅查询都不做；此前每个瓦片都把整章的字形过一遍，
  代价只随章高增长（2x 下 9010pt 章：128pt 与 1024pt 切片都是 ~90ms，一整页只要
  ~6ms）。瓦片起点同时吸到设备像素栅格，滚动时字形亚像素相位不变，光栅缓存能命中。
  回归测试用计数 `Resources` 断言窗口外不查字形。

- C ABI 有了头文件：`crates/ebook-abi/include/ebook_abi.h`，两个面
  （`eb_open`/`eb_request` 与 `eb_plain_*`）、`repr(C)` 结构体、`EQP1` 位图格式
  与所有权/生命周期都在里面。`cargo test -p ebook-abi --test header` 用
  `-Wall -Wextra -Werror` 真编译一遍，并用 `_Static_assert` 对齐 Rust 的
  `size_of`；头文件与 `pub extern "C" fn` 的符号集合必须相等，漏一个就红。
- C ABI 版本检查：`EB_ABI_VERSION` / `eb_abi_version()` /
  `eb_plain_abi_version()`，外加 `eb_struct_size(kind)`（`EbPageInfo` /
  `EbLoc` / `EbSelectionRect` / `EbLink`），宿主启动时能拒绝布局不一致的库。
- 标量面补齐（`eb_plain_*`）：书目元数据（`language` / `creator` / `publisher` /
  `identifier` / `date` / `description` / `cover_href` / `cover_mime` /
  `cover_len`）、spine 的 `id` / `media_type` / `linear`、TOC 的
  `href` / `fragment`、选区（`select` + `selection_rect_count` / `_rect` /
  `_text` / `_start` / `_end`）、链接解析（`resolve_link` /
  `resolved_fragment`）、`fragment_line`、`set_limits`。
- `Engine::page(index)`：单页元数据按下标直取，不再为了第一页把整章页表
  拉出来（`eb_plain_page_info` 因此从 O(页数) 变成 O(1)）。
- 发版/CI 去重：`1.100.0` 之前抄在三个 workflow 里，还配了一个“检查抄得对不对”
  的步骤。现在 `.github/actions/rust/action.yml` 一份，版本从
  `rust-toolchain.toml` / `crates/ebook-web/Cargo.toml` 经 `scripts/versions.sh`
  读；CI 直接跑 `scripts/check.sh`（本地与 CI 同一份闸门），不再各写一遍
  fmt/clippy/test/xtask。`scripts/check.sh` 里“golden 缺失就自动 bless”的兜底
  删掉了（快照已入库，自动覆盖只会掩盖回归）。
- release 矩阵扩到 Android（`arm64` / `armv7` / `x64`，用 runner 自带的 NDK
  clang）与 Windows（`x64`，MSVC 的 `ebook_abi.lib`）；每个 tar 里多带一份
  `ebook_abi.h`。
- 滚动模式：`Mode::Scroll` 把整章排成一页（`Page.origin == (0, 0)`，
  `Page.size.h` 是内容高度），`paint_window` 按内容 `y` 取瓦片。与分页共用同一份
  断行/块布局，`Page.origin` 与页切片契约不变。`Engine::layout_scroll` /
  `content_height` / `bitmap_window`，C ABI `eb_plain_layout_scroll` /
  `eb_plain_content_height` / `eb_plain_page_slice_raw`。

- 块级背景/边框：布局层现在会为 `background` / `border` 产出 `Op::Rect` /
  `Op::Border`。背景铺满边框盒、边框在背景之上；跨页盒按页切段，首段保留上边框、
  末段保留下边框、中间段只留左右。折叠外边距后的盒顶按实际内容位置计算。
- 内嵌字体支持 WOFF / WOFF2：`FontBook` 在加载入口用纯 Rust 的 `wuff` 解包成
  sfnt，再复用现有 harfrust 整形、read-fonts 度量与光栅链路；Web 端「加载本地字体」
  也接受 `.woff` / `.woff2`。解包失败通过 `FontBook` 诊断与 `eb_font_error` 暴露，
  不再静默丢弃。
- 阅读器翻页动画：淡入淡出与跟手滑动，设置面板新增「翻页动画」开关。
- **CSS `hsl()` / `hsla()`**：色相接受裸数字与 `deg`、负角绕回；饱和度/亮度必须是
  百分比，alpha 与 `rgb()` 共用规则（数字或百分比、越界钳制）。
- **CSS 一般兄弟选择器 `~`**：按 `prev_element` 链匹配任意前置元素兄弟，文本节点
  不打断；`p ~ p` 不再整条丢弃。
- **CSS 属性选择器**：`[attr]`、`=`、`~=`、`|=`、`^=`、`$=`、`*=` 与 `i` 标志；
  属性名按本地名比较，`[epub\:type="cover"]` 这类写法能命中。属性表随
  `ElemKey` 一起建，超预算的尾部属性按确定规则截断。
- **CSS `@import`**：`url(...)` / 引号 / 裸 URL 三种写法，媒体查询只取屏幕
  分支；相对路径按导入它的 CSS 解析，环与自导入去重，最多 8 层 / 32 个文件。
- **列表 marker**：`<ul>` / `<ol>` 的 `li` 现在画出 `•` / `1.`，`<ol start>`
  生效，`list-style-type: none` 能关掉；marker 自成一个 run、不并进
  `LineBox.glyphs`，不参与选区与复制；`text-align` / RTL 下贴在内容外侧。
- 引擎 Worker（`web/engine-worker.js`）：wasm 实例只存在于 worker 里，开书、注册
  字体、排版、整页光栅、命中/选区/链接查询全在那边；主线程只发 RPC，拿页元数据
  （`eb_page_meta`）、位图（`eb_page_bitmap`，`transfer`）和查询结果。开书只解析
  一次，字体只注册一次，整份 IR 不再穿过线程边界。

**IR 1.2 / 1.3 / 1.4**

- `Glyph.ch`：字形到原文字节的映射，命中测试与选区不再靠宽度反推。
- `Op::Link`：链接热区按行发射，与 `LineBox` 同形；渲染默认不画，SVG 输出 `<a>`。
- `Issue` / `IssueCode`：可恢复问题的诊断流（缺字、缺图、尺寸依赖内容、超限），
  与 `Op::Unresolved` / `DirtyBlock` 互补。
- `Limits`（`max_nodes` / `max_depth` / `max_text_bytes` / `max_pages` /
  `max_lines` / `max_image_pixels`）与 `LayoutResult.truncated`：超限返回合法截断 IR。
- `LayoutStats` 与 `LayoutResult::stats` / `stats_with_doc`；CLI `--stats` 打印页数、
  行数、字形数、op 数、IR 字节与估算内存。
- IR 1.4：`GlyphRun.weight` / `style` / `underline` 与 `TextStyle.underline`。
  文字样式不再依赖 FontBook 是否命中；宿主没装字体时也能用系统字体合成粗体/斜体。
- `eb_page_bitmap`：整页光栅由引擎完成（`paint()` + `ScaledSurface` + `RgbaSurface`），
  Web 端只 `putImageData`。字形光栅、图片解码、主题调色、下划线都不再由 JS 承担；
  粗/斜体是绘制期的 face 替换，不改 IR。
- `eb_page_meta` / `eb_fragment_line`：页盒子、行区间、本章进度与锚点行号直接来自
  引擎，宿主不再解码 IR。
- PNG + JPEG 图片解码（`zune-jpeg`），按归档路径做全书图片缓存。
- 移动端手势：左右 30% 轻点翻页，中间轻点切换工具栏；触屏横向滑动翻页。
- PWA：`manifest.webmanifest`、Service Worker 应用壳、192/512 图标；可安装、离线打开。
- 字体缓存：CJK 字体写入 Cache Storage（`ebook-fonts-v1`），第二次冷启动不再下载。
- 本地预览字体换成 PingFang SC Regular 的 GB2312 一级+二级子集：TTF 2.2 MB，gzip 1.5 MB；
  优先 gzip + `DecompressionStream`，缺字整段回退系统字体。
- 阅读设置：字号、粗体、行距、字距、页边距、对齐方式；目录顶部的章节下拉框移除。
- `eb_layout_style`：行距/字距/对齐作为独立排版入参，不再只能跟着字号等比缩放。

### Fixed

- **C ABI 出图是原子写**：`eb_plain_page_raw` / `_page_slice_raw` /
  `_scroll_band_raw` / `_scroll_slice_raw` 先写同目录的 `{path}.{pid}.{seq}.part`
  再 `rename`，宿主按「文件存在」判断瓦片可用时不会再读到只写了一半的 `EQP1`
  （滚动条带被取消/并发时那条一屏纸色的空白带）。
- **滚动章高按视口向上取整**：短章（题记、单段小节）至少占一屏，章尾是纸色，
  下一章从整屏边界开始；`tops` / 总高 / `scroll_spine_at` / `scroll_progress`
  都跟这张高度表走。排版失败的章仍是 0。
- **主题墨色只换默认字色**：`ink != 0` 现在只替换正文主导色（按文本字节数取），
  书里显式写的 `color`（链接蓝、`em` 红、警告框）保留。`set_ink` 的旧语义还在，
  需要整页一种颜色时仍可用；native 与 wasm 的 `page_bitmap` 都改了，C 头文件也
  补了 `ink`/`paper` 的说明。
- **`<rp>` 回退括号不再进入正文**：引擎自己处理注音，真实 XHTML 里的回退括号
  不会和基字、`rt` 一起排出来。
- **`text-indent` 按段落方向镜像**：RTL 首行从右边缩进；`text-align: end` 也不
  再把缩进算两次（LTR / RTL 都修）。
- **README 自相矛盾**：末尾还写着「缺字时该段退回浏览器系统字体」，与「现状与
  限制」和 `Op::Unresolved{FontMissing}` 的契约相反。回退路径已经删除：平台
  fallback 链不同会让同一本书在不同端分页不同，书签与跨端同步全部失效。

### Changed

- 渲染热路径不再为每个 `GlyphRun` 复制 `text`：`Surface` 新增
  `glyph_run_shifted`（默认实现兼容旧后端），`paint` 把平移交给后端，
  `RgbaSurface` 直接按平移后的 origin 绘制；`ScaledSurface` 只保留一次
  size/origin 复制。
- 排版侧少几次分配：flow → 组装直接 `move` run 文本；`line_link` 在文档无链接
  时短路、同一内联 owner 只查一次祖先链；`line_entries` 不再按字符分配
  `owner_chain`；`fit_hyphen` 用前缀和代替逐候选重算行宽。
- 仓库只保留源码：字体、EPUB 夹具、PWA 图标、iOS 启动图移出 git，由
  `scripts/setup.sh` / `scripts/generate.sh` 重建。新增 `fixtures/make_misc_epubs.py`
  与 `scripts/gen-icons.py`，所有生成物写进 `.gitignore`；CI 在测试前跑
  `scripts/generate.sh --skip-web`。
- Web 端 CJK 回退字体从 GB2312 子集 TTF（`cjk.ttf` + gzip）换成完整
  PingFang SC Regular WOFF2（`web/cjk.woff2`，约 5 MB）。woff2 自身已压缩，
  去掉 `DecompressionStream` 解压与 `.gz` 兜底分支，Cache Storage 直接存原始字节；
  `_headers` 与 Service Worker 缓存名同步更新。

### Removed

- `web/` 的 Canvas2D 绘制栈：字形 atlas、`drawOp`/`drawRun`/`drawGlyphRun`、
  `FontFace` 注册、章节图片解码。对应 ABI 一并下掉：`eb_glyph_bitmap`、
  `eb_font_desc`、`eb_font_face_bytes`、`eb_asset`、`eb_chapter_images`、
  `eb_use_layout`（主线程不再有交互状态副本，也就不需要装回）。

### Fixed

- C ABI 标量句柄表的 use-after-free：`with_engine` 原来在释放句柄表锁后才解引用
  裸指针，并发 `eb_plain_close` 可以在两步之间释放对象。现在表里存 `Arc<EbEngine>`，
  查表即克隆强引用，close 只摘表。
- Web 打开书泄漏整本字节：`open_book` 不再 `Box::leak`，书字节所有权登记在
  `BOOK_BYTES`，换书 / 新增的 `close_book()` / `eb_close_book` 会先丢掉借用者再
  按原分配回收。
- 解码后的 IR 遇到越界 span 会 panic（`release` 是 `panic = "abort"`，等于杀进程）：
  `Span::end` 改为饱和，`DisplayList::op_slice` / `glyph_slice` 越界返回空切片。
- 单个块的内联片段超过 65535 时 `Ch.piece` 的 `u16` 回绕，样式/链接会指到错误
  片段：片段下标改为 `u32`，并加 65537 片段的回归用例。
- `text-align: start/end` 没有按 `direction: rtl` 翻转，RTL 正文对齐是反的。
- `max_lines` 在 flow 之后才拦截，20MB 文本仍会排完整章：预算现在传进断行循环，
  超限立即收手（`truncated` + 单条 `LimitExceeded("max_lines")`）。
- `text-transform` 改变字符个数时（`ß` → `SS`）`LineBox.src` 末尾少算原文字节，
  选区会缺字符。
- `eb_last_error` 每次失败都 `mem::forget` 一条 `Vec<u8>`：现在错误串是原地
  复用的缓冲，连续失败不换指针、也不泄漏。
- `eb_version` 写死 `ebook-abi 0.1.0`，与 workspace 的 `0.2.1` 脱节：现在由
  `CARGO_PKG_VERSION` 编进来。
- 标量面返回的字符串指针原来是 thread-local，跨线程用（或换线程再取）就失效，
  只靠「调用都在主线程」的口头约定：现在是进程级、带 `Mutex` 的环形缓冲，
  任意线程调用都安全，寿命写进头文件（后续 64 次取字符串）。
- 无效句柄上的字符串 getter 返回 `NULL`：现在统一返回空串，宿主不必逐处判空。
- 外部链接的 `EbLink.spine` 沿用 reader 的 `0`（「相对当前章」没意义）：标量面
  统一说 `-1`，宿主只看 `spine` 也不会误跳第 1 章。
- `eb_plain_select` 的端点越界会返回 0 块矩形并留下一份空选区：现在给 `-2`
  并清空，不留下对不上号的矩形表。

- `web/selection.js` 漏解构 `onSwipeStart` / `onSwipeMove` / `onSwipeEnd` /
  `onSwipeCancel`，横向滑动一按就抛 `ReferenceError`。
- 拖选把每个 `pointermove` 都发一次引擎查询：现在合并到一个动画帧，晚到的结果
  按序号丢弃。
- PWA 冷启动：导航请求改为 cache-first + 后台回源，iOS 从主屏启动不再等
  一次网络往返（1s 白屏的主要来源）。预缓存逐项容错，单个图标失败不会让
  install 整体失败；`latin.ttf` 移出安装清单，首次用到时再缓存。
- iOS 启动图：按机型生成 `web/splash/*.png` 的 `apple-touch-startup-image`，
  并补 180px 主屏图标，避免页面首帧前的纯白闪屏。
- SW 在 wasm 就绪后立即注册；书架读取与 wasm 加载并行，开屏先出书。
- 未带哈希的 JS 改为 `Cache-Control: no-cache`，避免 Service Worker
  预缓存时被浏览器 HTTP 缓存挡住。发布时若改了 JS，仍需同步升 `CACHE_NAME`。

**排版**

- `Layout::layout_with`（带 `LayoutOptions`）与 `Layout::layout_parallel`：
  一次调用内的 `thread::scope`，输出与串行逐字节相同；`parallel` feature 在 wasm 关闭。
- `Reader`：命中、最近行回退、行/页查询、进度、锚点、链接、越界夹取。
- `Selection` / `SelectionRect` / `Reader::selection_text`：跨行跨页选区，矩形是页内坐标，
  反向选择自动 normalize，原文按 UTF-8 边界吸附。
- `TextMeasurer::shape` 与 `ShapeGlyph`：同字体文本整形成字形序列（默认逐字实现，
  `FontBook` 用 rustybuzz：kerning / ligature / 簇首字节偏移）。
- 双向文本：`unicode-bidi` 按 UAX #9 求段内级，按簇做视觉重排；`GlyphRun.dir` 与
  `LineBox.dir` 分离。
- 断字：`Hyphenator` 接口 + 内置英文 ushyphmax（Liang 算法），由宿主通过
  `TextMeasurer::hyphenator()` 注入；没有词典时 `hyphens: auto` 等同 `none`。
  内置 `English` / `en.pat` 由 `hyphen-en` feature 控制，默认不链入 wasm。
- `TextRules`：成对标点挤压、行末标点悬挂、中西文自动间距三个独立开关，默认全关；
  出处与浏览器差异见 [docs/text-rules.md](docs/text-rules.md)。
- 行内图片与 ruby：不再静默丢节点；尺寸未知时占位并记诊断。

**缓存与并发**

- 新增 `ebook-cache`：以输入指纹为键的有界 LRU（`LayoutCache`），
  `CacheStats { hits, misses, evictions }`；指纹覆盖文档/样式/文本/图片/字体/约束/策略版本。
- 确定性并行：任务只写自己的结果槽，按输入下标拼回；没有线程池、全局队列或 `thread_local`。

**格式层**

- TOC（EPUB3 nav / EPUB2 NCX）、章节链接、资源清单（图片/字体/样式）、
  书目元数据（作者/出版者/语言/日期/标识符）。
- 格式层诊断：`EpubIssueCode`（缺 spine 项、缺资源、XHTML 损坏、未支持 CSS、
  nav/ncx 损坏、重复 id、越界路径、重复 manifest、TOC 目标缺失）。
- `ebook-format::txt::TxtReader`：TXT 按“第 N 章 / Chapter N”标题行分章，
  超长文本按行兜底切分；spine、TOC 与逐章 `StyledDoc` 和 EPUB 同构。
- `ebook-web` 新增 `eb_open_text` / `eb_open_file`：纯文本走同一条排版、
  目录、选中与进度链路；`book_json` 补齐作者、出版者、标识符、日期、简介与封面路径。

**Web 阅读器**

- 书架：IndexedDB 持久化书籍字节、元数据与阅读进度；支持导入、搜索、删除，
  IndexedDB 不可用时自动退回内存。
- 阅读页：EPUB / TXT 共用目录、章节选择、进度条、选区复制、链接跳转，
  新增真实字号（px）、页边距、明亮/护眼/夜间主题设置，设置同样持久化。字号只改文档字形与行高，不改变页面容器；移除“页面铺满屏幕”开关，阅读区始终按可视区域排版。
- Canvas 阅读器按 `GlyphRun` 的 weight/style 生成字体串，并绘制 `underline`；
  `<a>` 使用浏览器默认链接蓝与下划线，标题/strong/em 不再丢失粗细和斜体。
- 移动优先响应式界面：书架 2–6 列自适应；阅读页按真实可视区域排版并铺满，
  顶部/底部工具栏、移动端底部面板、桌面抽屉、移动端工具栏自动隐藏和面板遮罩统一重做；工具栏改为覆盖层，显隐不触发重排。
- TXT 编码检测：BOM、严格 UTF-8，再按替换字符/控制字符评分选择
  GB18030 / Big5 / Shift_JIS / EUC-KR / windows-1252。
- `web/minify.sh`：生成可部署的 `web/dist`。JS 逐文件 minify 而不 bundle，
  保持相对 import 与 wasm URL；HTML 内联 CSS 压缩、去注释与缩进压缩；
  `--wasm-opt` / `--precompress` / `--serve` 按需开启。

**质量与文档**

- `scripts/check.sh`：fmt、clippy `-D warnings`、test、`xtask all` 一键闸门。
- `scripts/bench.sh` 与 `scripts/bench_baseline.txt`：layout / raster / IR codec 的
  中位耗时基线，超过 `BENCH_TOL`（默认 1.15×）退出 1；基线记录采集机器与 rustc 版本。
- `xtask bench`：`std::time::Instant` 采样，输出 `name<TAB>median_ns`。
- `.github/workflows/ci.yml`：stable + wasm32，缓存 `~/.cargo` 与 `target`，
  跑 fmt / clippy `-D warnings` / test / `xtask all` / `xtask size`。
- `docs/api.md`、`docs/design.md`、`docs/limits.md`、`docs/text-rules.md`：
  公开契约、两遍式设计、限额与中文文本政策。
- `crates/ebook-layout/tests/fuzz.rs`（1000 份随机文档）、
  `crates/ebook-raster/tests/fuzz.rs`（1000 页随机 op）、
  `crates/ebook-format/tests/fuzz_like.rs`（1000 次变异）：
  不 panic、不越界、重复执行逐字节/逐像素相同。

### Changed

- 整形后端从 `rustybuzz` 换成 `harfrust`（HarfBuzz 15.2 算法移植，基于
  `read-fonts`）：`FontBook` 在 `Metrics::parse` 时建好 `harfrust::Font` 并随
  `FontBook` 复用，shaping plan/layout 缓存不再每次 `shape` 重建；字体字节用
  `Arc<Vec<u8>>` 与度量/光栅共享，不额外复制。公共 `TextMeasurer::shape`
  契约（逻辑序、簇首字节偏移、返回宽等于字形宽之和）不变。
- 去掉 `ttf-parser`：cmap、upem、ascent/descent、advance 与 glyf/CFF 轮廓
  全部改由 `read-fonts`（harfrust 的底层）读取，光栅器仍是 `ab_glyph_rasterizer`；
  wasm gzip 反而小了约 11 KB。
- Web 阅读器交互优化：canvas 尺寸不变时不再重设 `width/height`；当前页 ±1
  预渲染到位图缓存，翻页/跟手滑动优先搬图；选区改画在独立 overlay canvas 上，
  拖动选区不再重绘正文页。
- TXT 适配器改为按行建模：认出来的章节标题行包成 `H1`，其余每个非空行单独包成
  `P`，不再把连续行合并成一个段落（换行即分段，空行不产生节点）。
- 阅读器在书没有内嵌字体时**按语言取字体**：拉丁仍用仓库内置的 `test.ttf`，
  中日韩优先读仓库自带的 CJK 字体（后改为 Noto Sans CJK SC 的 GB2312 子集），
  本地服务器直接加载，不再等 CDN；远程 jsDelivr 只作兜底。
  必须是 TTF/OTF，`ttf-parser` / rustybuzz 读不了 woff2。`?font=<url>` 可换源、
  `?nofont=1` 可退回宿主字体栈；缓存查找有 2s 超时，
  存储被策略禁用时不会卡住首屏。
- Web 字形渲染改为共享 atlas（最多 3 张 2048²，按 LRU 换代），字形吸附到整数
  设备像素：同一 gid 不再因亚像素相位复制成几十张 sprite。翻页/切章少掉每页
  几百次 `OffscreenCanvas` + `putImageData`，桌面 Edge 实测翻页 15–30 ms → 2–8 ms，
  切章 45 ms → 27–32 ms。
- 字体加载与首章排版并行：缓存命中（≤60 ms）直接等字体，冷启动则先用系统字体
  出首屏，字体就绪后 relayout。同语言换书复用 `FontBook` 与 atlas，不再重置字体、
  重画第一页；字体请求去掉 `cache: "no-store"`，交回 HTTP 缓存与 Service Worker。
- 阅读器支持 `?book=<url>&spine=<n>` 深链，直接打开指定章节（也方便截图/回归）。
- IR 1.1 → 1.4：新字段只在结构体末尾追加；IR 仍是 native 与 wasm 之间唯一的字节契约，
  `web/decode.js` / `web/encode.js` 与 `xtask contract` 同步。
- 分页改为明确的两遍式：flow 只做断行，paginate 只做页起点与切片；
  `Page.origin` 仍是排版流坐标，改分页不重写 op。
- 整形从“逐字 advance”改为可选 `shape`：`StubMeasurer` 走默认实现，golden 不受影响。
- clippy 在全 workspace 清零并启用 `-D warnings`；少数属于并行分支路径的
  风格 warning 用带理由的包级 `allow` 收口。
- README 增加 CI badge、脚本入口、验证矩阵、能力清单与“不做”边界，
  并把文档入口补到 `docs/text-rules.md`。
- bench 基线按 rustybuzz 之后的实现重新采集。
- 断行表删掉未使用的 `RI` 类：UAX #14 的 LB30a 尚未实现，这个枚举没有规则可挂；
  `data/gen_linebreak.py` 把 `RI` 解析为 `AL`，表少 `0x1F1E6..0x1F1FF` 一个区间，
  脚本重跑与入库表逐字节一致。

### Removed

- 未合并分支 `wt-b`（用 `glyph_bounding_box` 代替 `outline_glyph` 求光栅边界）作废：
  `Bounds` 现已带 `shear` 参数服务合成斜体，而 `glyph_bounding_box` 不经过 shear，
  照原样合入会让斜体字形的边界算错。

### Fixed

- **重进章节时图片变占位或串图**：`web/reader.js` 在本章第一次 `render()` 之后才设置
  `chapterImages`，已解码过的图片不会触发重绘，因此第二次进入同一章时首帧仍用上一章的
  `id → href` 映射，画出错图或占位（例如封面翻到下一章再翻回来）。现在图片表在首帧前
  就位；`web/tests/images.mjs` 增加「进入第二章再返回第一章」的回归。图片本身没有
  被释放，`imageCache` 只在开书/关书时清空。
- **图片不再溢出页面**：块级与行内图片的尺寸超过可用宽度时按宽高比等比缩到容器内
  （只缩不放），并修正 `width`/`height` 只给一维时的另一边推导。此前排版层完全
  按固有尺寸出图，手机上宽度 1000+ px 的插图只能看到左边一块。`max-width` /
  `min-width` 等尺寸属性仍未进入级联，当前行为等同于阅读器默认的「适配页宽」。
- **脏 XHTML 不再整章失败**：新增 `html_repair` 容错层（tokenizer + HTML 树构造
  恢复），严格 XML 解析失败后自动修复并重试。覆盖裸属性值（`href=http://...`）、
  裸 `&`、未闭合 void 元素、错配结束标签、可选结束标签、重复属性、多根片段、
  大小写不敏感等真实世界的 HTML 写法；仍失败时退化成纯文本，保证每章至少能
  出字。OPF / container / nav / NCX 走同一入口，避免一本坏 OPF 导致整本打不开。
  诊断码新增 `RepairedXhtml` / `TextFallback`。
- 实体展开在 `&` 后 64 字节内没有分号、且窗口落在多字节字符中间时会 panic；
  现已退到字符边界并补回归测试。
- 文本解码按浏览器顺序补齐：BOM → 无 BOM UTF-16 → 合法 UTF-8 → XML/`<meta
  charset>` → `chardetng` → UTF-8 lossy。native 构建用 `encoding_rs` 支持
  GBK / Big5 / Shift_JIS / EUC-KR / windows-125x；wasm 为体积预算保留
  latin-1/windows-1252，其余旧编码仍由宿主先解码。
- Calibre 常见的 `<svg><image xlink:href="cover.jpeg"/></svg>` 封面现在识别为
  图片，并用 `width`/`height` 作为固有尺寸；纯图片封面不再排版出 0 页。
- `<!DOCTYPE html>` 之外的坏 XHTML（未闭合标签、裸属性等）不再被判成
  `Malformed("xhtml")`；超深/超限章节降级为可读的纯文本而不是白屏。
- 目录里超长、无空格的章节名可以任意断行，不再把面板撑出横向滚动条。
- 目录/设置底部弹层关闭后只移出屏幕、阴影仍从视口底部漏出；关闭态现在同步
  隐藏，滑动动画结束后才彻底不可见。
- XHTML 带 `<!DOCTYPE html>`（pandoc / calibre / Sigil 的默认输出）不再被判成
  `Malformed("xhtml")`：解析时放行 DTD，实体仍由格式层展开。此前这类书每个
  章节都打不开（表现为「chapter N 排版失败」）。
- 浏览器阅读器不再给中日韩书自动装只覆盖拉丁的内置字体（否则整篇
  `font missing`）；换书时清空上一本注册的字体。量度字体与画布字体不一致时
  按字形 `dx` 逐字摆放，避免整词按自然宽绘制、下一词却按 `dx` 起笔造成的压字。
- `eb_layout` 失败时通过 `eb_last_error` 返回具体原因，JS 侧拼进错误消息，
  不再是笼统的「排版失败」。
- 浏览器阅读器首屏没装字体：排版退回固定 advance 的 stub，画布却用宿主字体，
  量出来的和画出来的不是同一套宽度，词内裂开、断行也与原生不一致。现在打开
  没有内嵌字体的书会先装内置字体；`drawRun` 不再按字符画，改为按空白切块
  （块内保留整形与 kerning，块间按字形 `dx` 前进），两端对齐的空格宽度
  因此精确复现。
- 选区文本按 UTF-8 边界向外吸附，不再切出半个字符。
- 超限结果不再产生悬空字形区间：截断后 `display.glyphs` 收敛到仍被行引用的最大下标。
- 链接/选区/进度的 wasm 查询在页号或位置越界时返回 `null` 字段，而不是 panic。

## [0.1.0] - 2026-11-18

首条完整链路：TXT / EPUB → 纯排版 → IR → SVG / 光栅 / Canvas2D。
本条目归纳到此为止的 23 条历史提交。

### Added

- **IR 契约**：`StyledDoc`（DOM + 已计算样式 + 原始锚点）、`LayoutResult`
  （`Page[]` + `DisplayList` + `RunMap` + `DirtyBlock`）、`Renderer`
  （`&LayoutResult` → 像素）。
- **IR 编解码**：`EBIR` magic + major/minor header + postcard 主体；`hash_of`
  提供 FNV-1a 缓存键；IR 版本 `1.1`。
- **IR op**：`GlyphRun`、`Rect`、`Border`、`Image`、`Unresolved`、`Clip`；
  裁剪 op 支持嵌套；`Fit::{Contain, Cover, Fill}`。
- **显式不确定性**：`UnresolvedReason::{ImagePending, FontMissing,
  SizeFromContent}` 同时进入 op 与 `DirtyBlock`，渲染层不猜尺寸/字形。
- **纯排版**：盒树、行盒构造、断行、分页、增量重排入口；`layout` 是全函数。
- **分页**：`orphans` / `widows` / `break-before` / `break-after` 在分页器结算；
  约束冲突时退回最满断点，不产生空页。
- **文本排版**：两端对齐、文本缩进、字距/词距、`text-transform`、
  `white-space`、`vertical-align`、完整 margin collapsing。
- **断行**：UAX #14 成对规则；属性表由 `data/unicode/LineBreak.txt` 生成，
  不引第三方断行 crate。
- **格式层**：TXT 适配器；EPUB 适配器（ZIP stored/deflate、`container.xml`、
  OPF、spine、XHTML、CSS 级联、命名实体、锚点映射）。
- **字体**：`ttf-parser` 读取真实 advance / ascent / descent / cmap；
  face 匹配、family 栈、字重/样式选择、合成粗体与斜体、亚像素定位。
- **字形光栅化**：`ab_glyph_rasterizer` 生成 alpha 位图，同一份字体字节同时
  服务度量与绘制。
- **渲染**：共用 `paint()` op 遍历；SVG 参考后端；RGBA8 光栅后端（整数混合、
  逐字节跨平台一致、`to_ppm()`）；Canvas2D 浏览器后端。
- **页边距**：`Page.inset` 携带页边距，后端按页面盒尺寸分配画布。
- **web**：wasm-bindgen 导出、postcard worker 协议、浏览器 EPUB 阅读器、
  可选字体加载、字体描述供 canvas 选择字重/样式、适配视口。
- **验证工具**：`xtask golden`（逐字节 IR）、`xtask contract`（JS 解码器
  解出再编回）、`xtask pixel`（逐页 FNV）、`xtask size`（gzip 预算）、
  `xtask parity`（native vs wasm 逐字节）、`xtask app`（DOM stub 端到端）。
- **不变量测试**：60 个随机文档 × 3 种页面尺寸，覆盖页覆盖、行不越界、
  y/页序单调、重复排版幂等、编解码往返不变；空文档与极小页面保持可序列化。

### Changed

- 文本从“字符 + 宽度”改为 glyph run：`GlyphRun` 持有 `text`、`glyphs` span、
  `font`、`size`、`dir`、`rotate`，选区与 Canvas2D 共用同一份数据。
- 分页结果从“页内坐标”改为“排版流坐标 + `Page.origin`”；改分页只移动
  origin，op 坐标不重写。
- 度量从 stub 改为注入式 `TextMeasurer`：`FontBook` 给真实度量，
  `StubMeasurer` 只用于确定性测试。
- 浏览器端从固定字体改为“可选字体 + 浏览器字体回退”，并暴露字体描述，
  避免量出来的和画出来的不是同一款字。
- 失败语义从静默空结果改为显式错误/`Unresolved`：打开失败、渲染失败、
  缺字都不再吞掉。
- `Li`/链接等 dead variant 清理，IR 只保留实际会产出的形状。

### Fixed

- 命名实体（`&hellip;`、`&rsquo;` 等）现在会展开，真实 EPUB 不再因为实体
  解析失败而打不开；未知实体保留原文本，不丢内容。
- 光栅后端渲染前清屏，并正确应用裁剪栈；重复渲染不再叠上一页的像素。
- 图片/字体缺失时产确定性占位与 `DirtyBlock`，不再由渲染层临时猜值。
- 页边距与页面盒尺寸一致：`from_page` 使用 `Page.box_size()`，内容不再被
  边距裁掉。
- XHTML/CSS 解析对未知属性、未命名实体和损坏输入更宽容，错误分类为
  `Unsupported` / `Missing` / `Malformed` / `OutOfRange`，不再统一吞成空文档。
- 浏览器阅读器对打开/排版/字体失败给出可见错误，并补上端到端 App 测试。
