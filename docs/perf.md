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
| meso | `meso/en/*`、`meso/images/*` | 打开一本真实书时，时间花在哪个阶段 | KB / glyph / px / page |
| macro | `macro/epub/*`、`macro/book/*` | 产品动作（开书、首屏、滚动帧）够不够快、占多少内存 | frame / KB |

meso 的每个阶段都属于一个 `group`，组里有一个 `total`。输出里的 `share` 就是
该阶段占 `total` 的百分比：这就是成本分布，不用猜。

固定阶段之外的内部拆分由 `ebook-ir/perf` feature 提供（bench 构建默认打开）：

| group | 阶段 |
|---|---|
| `meso/*/layout` | `flow`（已减去 shape）、`shape`、`units`、`paginate`、`assemble`、`other` |
| `meso/*/paint-cold` | `glyph`、`rect`、`image`、`other` |

关闭 feature 时 `perf::scope` 内联成空操作，调用点不需要 `cfg`，wasm 与发布
产物不进这段代码。多线程排版只统计调用线程。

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

## 7. 已暴露的问题（保持更新）

首轮基线已经指向几个明确方向。数字是 `perf` 档的原始 ns（不是归一化值）：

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
