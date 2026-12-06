# 宿主契约（Host Contract）草案

> 状态：**草案，未冻结**。这是第四份契约，和 `StyledDoc`、`LayoutResult`、
> `Renderer` 同级；它约束 `Engine` / `View` 这一层，不约束排版内核。
>
> 配套盘点见 [api-inventory.md](api-inventory.md)。本文只定义“宿主可以依赖
> 什么”，不规定内部缓存、tile、高度索引怎么实现。
>
> 当前状态：Rust 核心、C ABI（v8）和 postcard 面的**旧入口已删除**；宿主
> `quire-asuka` 尚未迁移。下一步只切宿主，不再保留旧符号。

## 摘要

- 这是第四份契约：前三份冻结数据，这一份冻结**宿主会话**。
- 宿主只依赖 **12 个 `View` 操作**：`begin` / `chapter` / `locate` /
  `locator` / `line` / `anchor` / `line_text` / `hit` / `select` /
  `link_at` / `page` / `render`；`Book` 生命周期另计。
- 持久化只存 `Locator`；`ViewPos` / 页号 / 百分比只用于显示。
- 分页和滚动不是两个模式，只是 `render` 的两种 `target`。
- 旧入口**直接删除，不做兼容层**；本项目只服务自己，不需要旧版本。

---

## 0. 为什么需要这层契约

现在冻结的是三份数据契约：

| 契约 | 状态 |
|---|---|
| `StyledDoc` | 冻结 |
| `LayoutResult` | 冻结 |
| `Renderer` | 冻结 |
| **`Engine` / `View`（宿主会话）** | **没有定义** |

宿主每天真正用的是第四份。删除旧入口前它有 92 个公开方法、97 个 C 导出，
并且同时存在两代入口：

- 旧版：`layout` / `hit` / `selection`（宿主叫 `lineText`） / `locator_at` /
  `locator_range` / `locate`，读“上一次排版的那一章”（`last`）。**已删除。**
- 新版：`view_*`，按 `spine` 取排版。

两代混用时，结果取决于中间哪一章被量过。一个已经复现的例子：

```
view_hit(...)            -> ViewHit { spine: 1, line: 1, byte: 5, ... }
locator_range(...)       -> Locator { spine: 0, node: 121, offset: 45 }
```

命中在第 1 章，locator 却落在第 0 章。这不是随机，是 `locator_range` 读了
`last`。宿主用它保存位置、做笔记、算选区，于是“有时候对、有时候错”。

这份契约的目标不是再加一层 API，而是把宿主需要的东西收成一组**显式、
顺序无关、可测试**的操作，然后让旧入口变成薄包装。

---

## 1. 术语

| 名字 | 含义 | 是否可持久化 |
|---|---|---|
| `Book` | 书的内容、章节、目录、修订号 | 是（内容本身） |
| `ChapterRev` | 一章内容的修订号，`chapter_rev(spine)` | 是（跟着 locator） |
| `ViewSpec` | 视口 + 样式 + 字体修订 + 限额；决定排版输出 | 是（用于判断缓存是否失效） |
| `View` | `ViewSpec` 下的一次阅读会话 | 否（可重建） |
| `ViewPos {spine, y}` | 视口顶边在某一章流坐标里的位置 | **否**，只用于渲染/命中 |
| `Locator {spine, node, offset}` | 原文里的稳定点，不依赖页/行/像素 | **是**，唯一权威位置 |
| `Page` | 由排版切出来的页；`start/size/inset/lines` | 否（由 `ViewSpec` 派生） |
| `Resolved {line, byte, y}` | 当前排版里的行/字节/行顶 | 否 |
| `Location {page, line, byte}` | 旧版页内位置 | 否（内部/兼容） |
| `Hit` | 命中结果：`spine + locator + line + byte + y` | 否（但 locator 可持久化） |
| `Selection` | 两个 `Locator` + 章内矩形 + 原文 | 端点可持久化 |
| `Render` | 像素 + `origin` + `inset` + `scale` | 否 |

三条硬规则：

1. **持久化只用 `Locator`。** 不存 `y`、页号、百分比、滚动偏移。
2. **`ViewPos` 是 `ViewSpec` 的投影。** 换字号/视口/字体后必须重算。
3. **`Page` 是派生视图。** 页高可以不统一（孤行外推会得到不同的 `size.h`），
   所以任何“页高相同”的假设都不成立。

---

## 2. 不变量

公开 API 必须满足下面十条；每条都要有测试。

1. **顺序无关。** 先量 A 再查 B，和先量 B 再查 A，结果相同。
   内部 `last` 只能当缓存，不能影响返回值。
2. **幂等。** 同一个 `(ViewSpec, spine, 输入)` 重复调用，结果相同。
3. **locator 往返。** `locate(spine, locator)` 得到的行/字节，再换回 locator，
   必须等于原 locator（内容未变时）。
4. **page / scroll 同源。** 同一段内容，分页目标和滚动目标画出的像素，在
   合成 `origin` 后逐字节相同；命中/选区矩形只差一个平移。
5. **spec 失效明确。** 改 `ViewSpec` 后，`ViewPos`/`Page`/百分比全部作废；
   `Locator` 仍然有效，重新 `locate` 即可。
6. **边距只应用一次。** `Render` 返回 `origin`/`inset`；宿主不再自己加
   `margin`、`scrollTopPad`、`page.origin`。
7. **没有隐藏模式。** 分页不是 `Mode`，只是 `render` 的目标范围；滚动也是。
8. **错误显式。** 核心不用 `-1` / `UINT32_MAX` 表示失败；适配层可以映射，
   但必须在一处映射。
9. **修订显式。** 换字体、换章节内容必须 bump 对应 revision；旧 `ViewSpec`/
   page/band 缓存自然不命中。
10. **复杂度预算。** `View` 核心操作不超过 12 个（`Book` 生命周期另计）；
    公开方法不超过 40 个；C 导出不超过 50 个。新增一个公开入口，必须
    降级/删除一个。

---

## 3. 最小操作

下面是目标形状，不是最终签名。核心是“每个问题只有一个入口”。

### 3.1 书

```
Book::open(source)                 -> Book
Book::chapter_rev(spine)           -> u64
Book::chapter_count()              -> usize
Book::toc()                        -> &[TocEntry]
```

### 3.2 会话

```
View::begin(book, spec)            -> View { fingerprint, chapters }
View::chapter(spine, measure)      -> Chapter { height, measured, ok }
```

`begin` 之后 `ViewSpec` 不可变；要改字号/视口就重建 `View`，不要改已有会话。

### 3.3 位置

```
View::locate(spine, locator)       -> Option<Resolved { line, byte, y }>
View::locator(spine, line, byte)   -> Option<Locator>
View::line(spine, line)            -> Option<ViewPos>
View::anchor(spine, fragment)      -> Option<ViewPos>
View::line_text(spine, line)       -> Option<&str>
```

`locate` 是 `locator` → 当前排版的唯一入口；`locator` 是反向换算；
`line_text` 是长按选词的唯一入口。三者都显式带 `spine`，不读 `last`。

### 3.4 命中与选区

```
View::hit(pos, x, viewport_y)      -> Option<Hit {
                                        spine, locator, line, byte, y
                                      }>
View::select(a: Locator, b: Locator) -> Option<ViewSelection {
                                        start, end, segments, text
                                      }>
View::link_at(pos, x, viewport_y)  -> Option<LinkTarget>
```

`Hit` 必须自带 `locator`；宿主不再“命中后再查一次 locator”。
`Selection` 必须自带两个端点 locator；每一章一段 `SelectionSegment`，矩形是
该章的章内流坐标。端点可以在不同章；宿主按 `segment.spine` 把段贴到对应章。

### 3.5 页

```
View::page(spine, y)               -> Option<Page {
                                        index, count, start, size, inset,
                                        line_from, line_len, progress
                                      }>
```

`page_count` / `page_at` / `page_info` 都是这一个操作的派生，不再各占一个入口。
`progress` 只用于显示；页高不假设相等。

### 3.6 渲染

```
View::render(target, scale, opts)  -> Render {
                                        pixels, origin, inset, scale
                                      }
```

- `target` 有两种写法，语义相同：
  - `Range { spine, y, height }`：滚动带子；
  - `Page(spine, index)`：分页。
- 分页只是把 `Range` 吸附到 `page.start`/`page.size.h`；引擎仍按同一份
  `LayoutResult` 画。
- `origin` 是位图左上角在内容坐标里的位置；`inset` 是位图比正文多出的边距。
  宿主点击时用 `content = origin + pixel / scale`，不再自己减 `margin`。
- `pixels` 的所有权可以是 owned / borrowed / 写文件，这是投影差异，不是语义
  差异。

### 3.7 可选能力

字体、图片、搜索、Store、高度索引导入导出是**独立能力**，不属于 `View` 核心：

```
Fonts::register(bytes/face)        -> FontId
Images::full(id)                   -> Option<Image>
Search::query(text, limit)         -> [SearchHit { range: LocatorRange, ... }]
Store::load/save(key)              -> ...
```

它们可以有自己的契约，但不能把 `last` 带进核心位置 API。

---

## 4. 坐标与持久化

### 4.1 坐标

| 坐标 | 原点 | 用途 |
|---|---|---|
| 章内流坐标 | 章内容顶部 `y=0`，内容左缘 `x=0` | 排版、命中、选区、`ViewPos` |
| 视口坐标 | 视口顶边 | `hit`/`link_at` 的 `viewport_y` |
| 位图坐标 | 位图左上角，设备像素 | 渲染输出 |
| 页坐标 | `page.origin`，页内容框 | 页元数据、分页目标 |

`Render.origin` 把位图坐标映射回章内流坐标。宿主只做一次：

```
content = origin + pixel / scale
```

### 4.2 持久化

保存阅读位置只写：

```
Saved {
  locator: Locator,
  chapter_rev: u64,
  fingerprint: Option<String>,   // 只用于提示“排版变了”
}
```

恢复时：

1. 若 `chapter_rev` 变了，locator 可能失效；用保存的上下文/引文做二次定位。
2. `locate(spine, locator)` 得到当前 `Resolved { line, byte, y }`。
3. 用 `line`/`y` 构造 `ViewPos` 渲染。
4. **不要**把 `ViewPos`、页号、百分比写进存档。

---

## 5. 分页不是模式

0.13 已经把分页和滚动统一成一份 `LayoutResult`。契约要延续这一点：

- 不要恢复 `Mode { Paged, Flow }`。
- 不要让宿主维护 `pageStarts` 或“章 top 表”。
- 分页 = `page.start` 到 `page.start + page.size.h` 的渲染目标。
- 滚动 = 自由 `ViewPos` 的渲染目标。
- 两者共用 `hit` / `select` / `link_at` / `render`。

如果某个需求只能在“分页模式”下表达，先问它是不是 `target` 的差异，而不是
新加一个会话状态。

---

## 6. 迁移计划

### 阶段 0：冻结与测试（现在）

- 冻结 `ViewSpec`、`Locator`、`Page`、`Hit`、`Selection`、`Render` 的语义。
- 不改模型、不改 ABI；只补测试和文档。
- 先写失败测试，覆盖“先画前缀、再查 locator/selection”的真实宿主顺序。

### 阶段 1：补齐核心（已落地一部分）

按第 3 节补缺口，**不是再加一套并行的 `view_*`**：

| 缺口 | 状态 | 实现 |
|---|---|---|
| `locate(spine, locator)` | 已落地 | `Engine::view_locate` |
| `locator(spine, line, byte)` | 已落地 | `Engine::view_locator` |
| `locator_range(spine, a, b)` | 已落地 | `Engine::view_locator_range` |
| `line_text(spine, line)` | 已落地 | `Engine::view_line_text` |
| `Hit.locator` | 已落地 | `ViewHit.locator` |
| `Page.count` | 已落地 | `PageBox.count` |
| 跨章选区 | 已落地 | `Engine::view_select` 返回 `ViewSelection` 分段 |
| `page(spine, y)` 合并 | 待做 | 合并 `page_count`/`page_info`/`page_at` |
| `render(target)` 合并 | 待做 | 合并 `tile*`/`bitmap` |
| C ABI 新入口 | 已落地 | `EbViewHit`/`EbPageInfo` v8；`_view_locator` / `_view_locate` / `_view_locator_range` / `_view_line_text` / `_view_select` |

**不做兼容包装。** 旧入口已删除；不保留一个 major 的兼容层。

### 阶段 2：宿主切换

宿主按顺序改：

1. `lineText` → `viewLineText(spine, line)`
2. `locatorAt` / `locatorRange` → `viewLocator(spine, line, byte)` /
   `viewLocatorRange(spine, a, b)`
3. `goTo` / `follow` → `viewLocate(spine, locator)` /
   `viewLinkAt`，不再靠“先 `chapterHeight` 把 last 顶过去”
4. 删除宿主自己的 `pageStarts`、`percent`、`chapterAtContent` 里的几何推导
5. 统一 `scrollAt` 与 `scrollTopPad` 的坐标语义（只保留一种）

### 阶段 3：删除旧入口（已完成）

- 宿主切换完成后，直接从 `Engine`、C ABI、web 导出里删除旧页/`last` 入口。
- 不保留包装、不保留旧版本符号；C ABI 已直接升 v8。
- 删除后 `Engine` 公开方法 72，C 导出 87；下一个目标是继续合并到 ≤ 40 / ≤ 50，`last` 依赖 0。

---

## 7. 验收测试

| 测试 | 覆盖 |
|---|---|
| 顺序无关 | 打乱 `chapter`/`page`/`hit`/`select`/`render` 的调用顺序，结果不变 |
| 错章回归 | 先量第 0 章，再命中第 1 章前缀；locator/selection 必须落在第 1 章 |
| 前缀一致 | 前缀的 `hit`/`line` 与整章排版对同一点相同；端点能换回同一 locator |
| locator 往返 | `locate` → line/byte → locator 相等；换 spec 后 locator 不变 |
| page/scroll 同源 | 同一 range 两种目标，像素/矩形在 `origin` 合成后相同 |
| 边界 | 页顶、页底基线、章缝、最后一页、push-out 页高、空章、单行章 |
| 内边距 | 上/左/右 inset；点击、marks、page 位图、band 各一次 |
| 在线替换 | `chapter_rev` bump 后 page/band/marks 失效并重建 |
| 错误 | 无书、无 view、越界；核心不靠哨兵值 |
| 五面一致 | Rust、C 标量、postcard、wasm、Asuka wrapper 跑同一组 fixture |

其中“顺序无关”“错章回归”“前缀一致”“page/scroll 同源”是这次必须补的四条；
它们能直接抓住 `locator` 错章、前缀半章和页尾/页缝的回归。

---

## 8. 复杂度预算与停止条件

| 项 | 现在 | 目标 |
|---|---:|---:|
| `Engine` 公开方法 | 72（旧入口已删） | ≤ 40 |
| C ABI 导出 | 87 | ≤ 50 |
| `View` 核心操作 | 未定义 | ≤ 12（`Book` 生命周期另计） |
| 渲染语义 | 5 个入口 | 1 个语义 + owned/borrowed |
| 位置类型 | `ViewPos` / `Locator` / `Location` 混用 | 持久化/跨调用只认 `Locator`；`ViewPos` 只活在一次渲染/命中里 |
| 读 `last` 的公开方法 | 0 | 0 |

停止条件：

- 连续两个 release 不改模型、不改 ABI。
- 每个 bug 先有一个“宿主真实调用顺序”的失败测试。
- 公开导出数量只能降；CI 加计数闸门。
- 新增一个公开入口，必须降级/删除一个。

没有停止条件，“正确”就永远是移动目标。

---

## 9. 不做什么

- 不再恢复 `Mode { Paged, Flow }`。
- 不再引入全书 `y` 作为内容位置。
- 不让宿主维护页表、章 top 表、百分比几何。
- 不为每个宿主面写一套独立逻辑；Rust 是唯一实现，其余是投影。
- 不在没有失败测试的情况下加新机制。

---

## 10. 待决问题

1. `Hit` 是否直接带 `line_text`？带的话长按只调一次；不带的话多一次
   `line_text(spine, line)`。两者都可接受，但不能回到 `last`。本轮先分开。
2. C ABI 的跨章选区形状：已定为 `EbViewSelection`（两个 `EbLocator` +
   扁平 `EbViewSelectionRect`，每块带 `spine`）。旧 `EbSelection` 已删除。
3. `page` 是否返回 `count`？已定：`PageBox` / `EbPageInfo` 都带 `count`。
4. `render` 的 `target` 是否允许 `Page(spine, index)`，还是只允许 `Range`？
   只允许 `Range` 更小，但宿主需要先 `page` 一次。
5. `ViewPos` 在 `types.rs` 的注释说它是“书签唯一的位置类型”，和 `Locator`
   的文档冲突；需要改成“渲染/命中的临时位置”。
6. `view_progress` 依赖已测量章数，是估计值；契约里明确“只用于显示”，
   不作为位置或排序依据。
