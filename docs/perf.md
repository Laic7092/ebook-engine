# 性能与占用

性能不是“跑分”，是三条可回归的契约：**单位成本**、**成本分布**、**占用**。
这一页说明 `xtask bench` / `scripts/bench.sh` 的模型，以及怎么加用例、怎么调预算。

## 1. 为什么不用绝对 ns 当基线

同一份代码，插电和电池能差 2 倍，换台机器能差 5 倍。把绝对 ns 写进基线，等于
把“今天这台机器多快”也写进去了：本地一红，你分不清是代码退步还是机器降频。

所以**每个用例采样前后各跑一次**固定参考负载（4 MiB memcpy + 1M 次依赖链
xorshift），各取中位数，再取两次中较小的一个作为该用例的 `calib_ns`。所有结果
同时输出：

```
ns    本次中位耗时
norm  ns * 1e6 / calib_ns      ← 闸门只看这个
```

前后各量一次是为了跟住一轮 30 多秒里的降频/恢复；用中位数而不是最小值，是因为
被抢 CPU 时分母不该被压得过低。`norm` 把频率、电源策略、散热整体约掉；换机器后
仍会因 ISA/缓存有别，但量级一致。绝对 `ns` 只打印给人看，不参与 gate。

## 2. 三层用例

| 层 | 名字 | 回答的问题 | 单位 |
|---|---|---|---|
| micro | `micro/shape/*`、`micro/raster/*`、`micro/codec/*`、`micro/image/*` | 单个算法每单位工作量多贵 | glyph / px / op / KB |
| meso | `meso/en/*`、`meso/zh/*`、`meso/images/*` | 打开一本真实书时，时间花在哪个阶段 | KB / glyph / px / page |
| macro | `macro/epub/*`、`macro/book/*`、`macro/zh/*` | 产品动作（开书、首屏、滚动帧、拖字号）够不够快、占多少内存 | frame / char / KB |

meso 的每个阶段都属于一个 `group`，组里有一个 `total`。输出里的 `share` 就是
该阶段占 `total` 的百分比：这就是成本分布，不用猜。

固定阶段之外的内部拆分由 `ebook-ir/perf` feature 提供（bench 构建默认打开）：

| group | 阶段 |
|---|---|
| `meso/*/layout` | `flow`（已减去 shape）、`shape`、`units`、`paginate`、`assemble`、`other` |
| `meso/*/paint-cold` | `glyph`、`rect`、`image`、`other` |

关闭 feature 时 `perf::scope` 内联成空操作，调用点不需要 `cfg`，wasm 与发布
产物不进这段代码。多线程排版只统计调用线程。

中英文各有一条 `meso` 流水线，阶段名逐项对齐，可以直接横着比：`meso/zh`
用 `fixtures/zh-novel.epub` 第 1 章（散文，真实用字分布），
`meso/zh/dense/paint-cold` 用第 2 章（稠密语料，一页几乎没有重复字形）——
那是中文冷光栅的上界。字体是 `fixtures/font/zh.ttf`（文泉驿微米黑的子集，
见 `fixtures/font/NOTICE-zh.md`）。

两个中文夹具都不入库（和别的夹具一样）。`scripts/generate.sh` 生成：
`fixtures/zh-novel.epub` 只用 Python 标准库；`zh.ttf` 需要
`pip install fonttools`（`ZH_FONT_SRC` 可指定别的中文字体），
因为要裁子集——用 5 MB 全集中文体会让 `meso/zh/font` 量的是字体解码而不是排版。
缺夹具时 `scripts/bench.sh` 直接停下并给出这句提示，不会跑到一半才报错。

`bytes` 与的时候由计数分配器给出：采样窗口内净存活的**峰值**（不是累计分配）。
macro 还会输出 `Engine::memory_usage()` 的分解（IR、跨章缓存、图片、字体…），
这些计数器可以直接写进预算。

能耗在 Linux 上读 RAPL（`/sys/class/powercap/*/energy_uj`）。WSL/部分 AMD 机器
没有这个接口，输出 `energy_j: n/a`，不猜、不估算。

## 3. 输出格式

stdout 是机器格式（`scripts/bench.sh` 消费）：

```
# bench: os=... arch=... cores=... load1=... power=... calib_ns=... profile=...
# name<TAB>ns<TAB>norm<TAB>norm_per_unit<TAB>units<TAB>unit<TAB>share<TAB>bytes<TAB>counters
meso/en/layout	359620	216920.002	132.4298	1638.000	glyph	19.1		 nodes=43;...
```

stderr 是人看的分位表（p50 / p90 / max / CV）。高负载或电池状态下会打
`# warning:`，这时绝对数只作参考；`norm` 仍可用于 A/B，但最好插电、空闲时再采基线。`CV > 0.15` 的项先别拿来 gate，
说明这一项在这个环境下还没测稳。

`scripts/bench.sh` 默认跑 3 个独立进程，每个用例取各进程 `norm` 中位数的中位数，
`bytes` 取最大值。

## 4. 闸门

`scripts/bench_budgets.txt`（入库）：

```
name<TAB>metric<TAB>limit
```

`metric` 可以是 `norm`、`norm_per_unit`、`ns`、`units`、`bytes`，或任意计数器名
（如 `total_bytes`）。预算按 `norm` / `bytes` 写，跨机器成立。

预算的用法是**棘轮**：先给当前值约 1.5x 的余量，优化后收紧。不要因为一次红就
直接抬预算；先看分位表和 share，判断是环境还是代码。

本机 A/B（不入库）：

```
scripts/bench.sh --save     # 插电、空闲时记录 .cache/bench-local.tsv
scripts/bench.sh            # 与本地基线比，默认 1.15x 容差
```

`--save` 记录的是 `norm` 与 `bytes`，所以电池状态下保存、插电后跑也不会误报。

## 5. profile

发布产物用的是 `release`（`opt-level = "z"`，为 wasm 体积）。拿它测速会把“体积
换速度”的代价记到代码头上，所以 bench 默认用 `[profile.perf]`
（`release` + `opt-level = 3`）。要测真实产物：

```
BENCH_PROFILE=release scripts/bench.sh
```

两份 profile 的数字不要混用；预算表不区分 profile，切换前先重跑一次确认。

## 6. 加一个用例

在 `xtask/src/bench/cases.rs` 里：

```rust
push(out,
    "meso/en/mystage",      // 层级/场景/阶段
    "meso/en",              // 所属 group（要有 total 才有 share）
    false,                  // 是否是 total
    "KB",                   // 工作量单位
    input.len() as f64 / 1024.0,
    measure(LIGHT, || { /* 只做这一件事 */ }),
);
```

三条规矩：

1. **只测一件事**。准备数据放在计时闭包外，`clone`/读文件要么算进 stage，要么
   明确不算，别混。
2. **单位可解释**。`glyph`、`px`、`KB`、`page`、`frame`，不要用“次”糊过去。
3. **冷热分开**。首屏和稳态是两个数：`paint` 与 `paint-cold`、`shape/miss` 与
   `shape/hit` 都要有。

## 7. 中文是另一本账

同一台机器、同一个 `600×800` 页、同样 19px，`meso/en` 与 `meso/zh` 的对比
（perf 档原始值）：

| | 英文（`en.epub` 第 1 章） | 中文（`zh-novel.epub` 第 1 章） |
|---|---|---|
| 字形数 / 不同字形 | 1,638 / **39** | 7,012 / **184** |
| `layout` | 279 µs | 2,080 µs |
| └ per glyph | 166 ns | **296 ns** |
| `paint-cold` | 500 µs | 1,280 µs |
| └ `glyph` 占比 | 96.0% | **98.0%** |
| `paint`（暖） | 165 µs | 318 µs |
| `total`（含 open/chapter/codec） | 1.13 ms | 3.90 ms |
| 单字形冷光栅 | ~0.9 µs / 16px | **3.5 µs / 19px** |

四点结论：

1. **光栅是绝对大头，而且汉字比拉丁贵 3 倍/像素**：`paint-cold/glyph` 98%，
   19px 汉字 328 像素、3.5 µs/字。拆开看（§7.1）：轮廓解码+展平 1.24 µs、
   扫描线 1.94 µs、A8 量化 0.27 µs、分配 0.04 µs。汉字贵在**边多**——
   一个字平均 99 条折线、195 次「线段×行」，每条边每行的固定开销就是成本，
   SIMD 救不了短 span。稠密章（`meso/zh/dense/paint-cold`）2.27 ms/页，
   是散文章的 1.8 倍：用字越分散，冷启动越贵。
2. **中文排版贵在哪，已经查清了**：把同一本书的 `dc:language` 改成 `en`
   （`GENERIC` 档案、贪心断行）再排一次，`layout` 从 2.08 ms 掉到 **1.47 ms**
   ——**37% 是 `ZH_HANS` 档案本身**：Knuth–Plass 整段挑断点（中文每个字都是
   候选，DP 的内层窗口约 45 个候选）、分档均排、压行。剩下的 209 ns/glyph
   对英文的 164 ns 只贵 1.3 倍，差额是 cmap（20k 条子表 16 ns/次、
   每字符 2–3 次）和逐字断行判定。
   这条路径上已经拿掉三处纯浪费：候选断点的行末挤压/悬挂预算成数组
   （原来在内层 DP 里对同一个 `b` 反复二分查标点表）、超出“能挤回来”的
   上界直接收手、全 LTR 段落跳过整段 UAX #9（中文正文几乎都命中）。
   `layout` 2.65 ms → 2.08 ms，**输出逐字节不变**（新增
   `tests/golden/zh.ir` 盯这条路径）。
3. **拖字号是中文阅读器的专属热路径**：`macro/zh/font-size-drag` 每步
   **2.5 ms**（6 步 15 ms）。字号没有量化档位（`RasterKey` 用的是
   `px.to_bits()`），滑杆每动一点就是一屏新字形。中文一屏 ~650 个字，
   拉丁只有 ~40 个不同字形，所以这个成本几乎只有中文付。
4. **首屏**：`macro/zh/first-screen` 2.5 ms，对比 `macro/epub/first-screen`
   250 µs。渐进首屏对中文同样有效（排到一屏就停），但它救不了字形光栅——
   一屏要见 200+ 个新汉字，这本来就是首次打开的固有成本。

### 7.1 光栅器：自己写了一个，然后量到它的天花板

原来每个字形要解码两遍轮廓：一遍只为算包围盒（1.11 µs），一遍才画（1.24 µs
里含解码）。现在一遍解码同时产出包围盒和设备空间折线，省掉的是整份 1.11 µs。

第二刀是 `A8` 量化。`.round()` 在 x86-64 上是 libm 的一次函数调用，每个像素
一次；换成「按符号补 0.5 再截断」（对非负值与 `round` 逐位相同）就快 3 倍。

第三刀是把 `ab_glyph_rasterizer` 换成自己写的定点版本（`ebook-font/src/raster.rs`，
约 280 行含测试）：同一套 font-rs 斜坡数学，但全整数、每段只做一次除法、
累加缓冲每行带两个填充位不再逐次查边界、前缀和与量化合成一趟。结果：
同一个字形从 5.3 µs 到 3.5 µs（`paint-cold/glyph` 1.55 ms → 1.25 ms）。

**为什么只有 1.7 倍，而不是原先估的 4 倍**：把成本拆到底就明白了——
19px 汉字 99 条边、195 次「线段×行」，每次迭代的下限是 ~10 ns（30 个周期：
一次乘、一次移位、一次分支、两三个 store），光栅本身 1.94 µs 就顶在这儿；
`ab_glyph_rasterizer` 也在同一水平（2.07 µs）。剩下的 1.24 µs 是 read-fonts
解码 + 曲线展平，0.27 µs 是量化。也就是说**架构下限 ≈ 1.5 µs/字**，
真实落地 3.5 µs；要再快只能减少折线段数，那是画质换速度：

| 展平系数 | 折线/字 | 单字 | 冷绘一页 | 最大形状偏移 |
|---|---|---|---|---|
| 200（现在，≈1/800 px） | 99 | 3.5 µs | 1.28 ms | — |
| 25（≈0.01 px） | 66 | 2.9 µs | 1.05 ms | 0.2 px |

0.2 像素的笔画挪动在 19px 上已经开始能被感知，所以没采纳；系数留在代码里
当旋钮（`curve_steps` 的注释）。

一个精度坑值得记下来：逐行 `x += (step*ddy)>>10` 每行都会丢掉不到一个亚像素
的余数，几十行累积下来是**系统性**偏移——48px 的斜边上偏了 0.05 像素、
灰度差到 20 级。改成用高精度累加、每行只在用之前移一次位，误差就回到 1 级
以内。逐像素和改动前对比：整页平均差 0.014 级、最大 2 级、超过 8 级的像素 0 个。

顺带确认的两件事：`macro/zh/scroll` 0.32 ms/帧，和英文的 0.36 ms 同量级
（暖帧是面积受限，不是字形数受限）；`macro/zh/reopen` 0.6 ms，说明整章 IR +
字形位图的持久化对中文更值钱（英文这笔账只有 1/6 大）。

## 8. 已暴露的问题（保持更新）

首轮基线已经指向几个明确方向。数字是 `perf` 档的原始 ns（不是归一化值）：

- ~~**中文 `flow` 每字 227 ns，原因不明**~~：不是 cmap，是 `ZH_HANS` 档案的
  Knuth–Plass 断行 + 分档均排（见 §7）。同一段文字换 `GENERIC` 档案就掉
  37%，所以这不是“中文更慢”，是“中文排得更多”。能省的只有实现里的浪费：
  行末挤压/悬挂预算、DP 提前收手、全 LTR 段落跳过 bidi，已经做完
  （2.65 → 2.08 ms，字节不变）。
- **字号没有量化档位**：`RasterKey` 用 `px.to_bits()` 做键，拖字号滑杆每
  0.02 倍就是一整屏新字形（`macro/zh/font-size-drag` 2.5 ms/步，中文专属）。
  修法有两条：排版层把字号量化到 0.5 px 档（确定性不变，但会动 golden），
  或者光栅层按档位取整后缩放（会糊，不推荐）。先量，再决定。
- **光栅的架构下限已经摸到**：19px 汉字 195 次「线段×行」× ~10 ns ≈ 1.9 µs，
  加解码 1.2 µs、量化 0.3 µs。想再快不是优化，是换表示（更少的折线段、
  或者干脆不做 AA），都会动画质。
- **中文冷首屏的固有成本**：一屏 200+ 个新汉字 × 6.4 µs ≈ 1.3 ms 光栅。
  想把它压下去只有“字形位图跨会话复用”（已做）和“预生成字体子集/
  atlas”（宿主侧）。光栅器换算法（signed-area coverage）能到 2–3×，
  但汉字短 span 吃不到 SIMD 红利，别指望 10×。
- **`meso/zh/dense/paint-cold` 是上界而不是常态**：2.80 ms/页，散文章 1.54 ms。
  定预算时用散文那本，稠密那本单独当上界看着。
- ~~**`decode_image_scaled` 名不副实**~~：PNG 现在是**流式**解压（16 KB 块）
  加逐行反滤波，边解边按目标尺寸区域平均：
  - 6 MP 缩放解码 100.5 → 31.4 ms（16.8 → 5.2 ns/px）；
  - 峰值内存约 60 MB → **2.7 MiB**（只有目标图本身）；
  - IDAT 分块直接借用输入字节，不再复制整条压缩流；
  - 输出与“完整解码 + 降采样”逐字节一致。
- ~~**图片缩放 ~24 ns/输出像素**~~：不透明快速路径 + 按列预计算定点坐标，
  24.8 → 10.8 ns/px（`blit-full`），输出逐字节不变。剩余开销主要是 4 抽头
  采样本身和源图随机访问。
- ~~**PNG 解码 ~17 ns/px**~~：filter 分支化、去掉逐字节边界检查、定长块展开，
  再加流式解压，13.8 → **1.6 ns/px**（6 MP 82.8 → 9.9 ms，约 8.4×），
  峰值 23 MiB 就是输出 RGBA 本身。JPEG 仍 ~5.4 ns/px。release 档未重测。
- **JPEG 没有 DCT 缩放**：`zune-jpeg 0.5` 不支持按 1/2、1/4 解码，
  `decode_image_scaled` 对大 JPEG 仍是“完整解码 + 降采样”。要省这块只能换
  解码器或自己按 MCU 降采样。
- ~~**`meso/images/total` 用了 eager open**~~：总数 3.08 → **1.10 ms**。
  同时把 `open-eager` 挪到独立分组，它不再稀释流水线各阶段的占比。
- ~~**每章重开一次 EPUB**~~：`FormatAdapter::chapter` 之前每次 `EpubReader::open`
  （连带预读字体），40 章就白付 40 次；现在只走 `open_lazy`。
- **`EpubReader::open` 预读所有内嵌字体**：1.98 ms，而 `open_lazy` 是
  44.5 µs（**44×**）。生产的 `Engine::open` 走 lazy；
  `meso/images/open-eager` 保留这个用例是为了记住这个坑，不应把它当成正常
  打开成本。
- **`asset()` 在惰性 reader 上返回 `None`**：`open_lazy` 不建资产缓存，调用
  `asset()` 会静默降级。内核走 `asset_owned`，bench 里原来的尺寸探测也已改
  成它；宿主别在 lazy reader 上指望 `asset()`。
- ~~**字体解析占首屏 ~17–20%**~~：`build_cmap` 原来把每个 Unicode cmap 子表
  展开成 `(code, gid)`，排序去重后再二分；700 KB 字体光这一步就 **281 µs**
  （其中排序 ~200 µs）。现在只保留按偏移去重的子表，查询时走 read-fonts 的
  `map_codepoint`（它本来也是二分）。`meso/en/font` **282 µs → 20 µs**
  （归一化 201.7K → 14.2K，-93%）；单次查表 7.3 → 4.4 ns，并不更慢。
  字体解析不再占首屏的两位数百分比。
- ~~**每个字形重建 256 项 alpha LUT**~~：不透明墨色的覆盖率就是 alpha
  （`div255(255·c) == c`），快路径直接用它，不再为每张位图建表。
  `meso/en/paint` 归一化 147K → 120K（**-18%**），`paint-cold` 439K → 405K
  （-8%），输出逐字节不变。
- **`paint-cold/glyph` 现在占冷首屏 96%**：扣掉混合后，大头是真正的光栅化
  （`micro/raster/miss` 7.5–8 ns/px）和轮廓走两遍——先用 `Bounds` 求包围盒、
  再走一遍写覆盖率。19px 下 bounds 一次约 251 ns/字形（≈13%），第二遍
  + 光栅器 ≈1.6 µs。想再快只能从光栅器或“直接用 glyf 头里的 bbox”下手
  （后者会改变位图尺寸，需先补 parity）。
- **layout 内部**：`flow` 约 68%、`shape` 约 30%，`units` / `paginate` /
  `assemble` 合计 <2%。`flow` 里每字符至少两次 cmap 查询
  （`select_char` 一次、`covers` 一次），是下一步可以合并的地方；
  `shape` 阶段包含“整形 + 簇/字符组装”，冷热差才是 harfbuzz 本身。
- ~~**长章首帧是 O(章长)**~~：`flow_tile` 原来要先 `flow_exact_height` →
  `focus` 把整章排完才能取窗口。现在改为**首屏前缀**：`Layout::layout_flow_bounded`
  从 0 排到“盖住这一带”就收手（`Flow.partial`），前缀放在独立的 `tile`
  槽里，不顶替 `last`；`flow_window` 只在带子真的越过章尾时才实测章高。
  超长单段落还有第二层：整形/断行本身是 O(段落长)，有预算时先按字符上限
  展平 + 整形，不够一屏再成倍放宽。
  `macro/book/first-tile`（每章 235,200 字符、且是**一个**段落）：
  **45.7 ms → 1.4–1.5 ms（约 32×）**，归一化 33.7M → 1.1M。
  现实中按段落分章的书更快（实测 1.2 ms）。`flow_prefetch` 负责把整章补上
  （宿主应在首帧上屏后调用）；`flow_complete()` 告诉宿主当前 `blocks()` 是不是整章。
- **跨会话持久化**（`ebook_ir::Store`）：整章 IR 与字形位图都可以交给宿主
  存（磁盘、IndexedDB）。键是输入哈希（文档+字体+页宽+样式+模式+策略版本），
  内核不做 I/O、没有失效逻辑。`macro/book/reopen`（同一 store 第二次打开
  同一本书、整章 235,200 字符）**2.0 ms**，对比现场排版 ~46 ms。
  字形位图的键是字体内容摘要 + 合成标志 + 字形号 + 量化后的字号/相位，
  换字体/换光栅器版本自然失效。
- **冷启动首屏**：`paint-cold/glyph` 占 96%，`image` 在封面页只占 0.1%；
  图片多的页面单独看 `meso/images/*`。
- `release`（`opt-level="z"`）与 `perf` 的差：端到端 **1.8×**，IR decode
  **4.5×**，layout **1.4×**。体积档的代价是真实的，性能问题不能拿 release
  数字下结论。
