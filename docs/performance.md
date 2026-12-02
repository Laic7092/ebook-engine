# 性能：第一性原理审计与优化路线

> 状态：2026-12-02，审计对象 `6d62b4b`（Flow 重构之后、web 半屏 tile）。
>
> 结论：**没有接近极限。** 当前的耗时不是“再优化几个循环”能解决的，而是
> 编译目标、软件光栅、全量布局、全图解码、单锁串行和逐块分配共同决定的上限。
> 本文把“为什么慢”和“先改什么”固定下来，避免下一次又从 trace 表层开始猜。

## 0. 结论

- 现在 engine 的 performance ceiling 是**结构性**的，不是某个函数慢。
- `10x` 不是靠一个热点函数，至少要同时动：编译目标、图片解码、tile 缓冲、
  字形缓存；再往上是增量布局、SIMD、并行和渲染模型。
- **性能是独立于 Flow / 路线 A 的一条线。** 不要为了性能把 Engine 重新变成
  持有滚动状态的会话；也不要用 host 调度去掩盖 engine 的固定成本。
- 低性能设备仍然需要 tile 缓存和预取。目标不是“删掉调度”，而是把单块工作
  压到足够小，让调度可以保持粗粒度。

## 1. 已有证据

### 1.1 浏览器 trace

`flowTile` 为半屏 tile，`frame` 为 144Hz 模拟环境。

| 项目 | 数值 |
|---|---:|
| `flowTile` 调用 | 359 |
| `flowTile` avg | 4.93 ms |
| `flowTile` p95 | 6.73 ms |
| `flowTile` p99 | 7.83 ms |
| `flowTile` max | 9.00 ms |
| `flowTile` > 7 ms | 10 / 359 |
| `flowPrefetch` max | 69.31 ms |
| `flowPrefetch` > 7 ms | 3 |
| 主线程 `RunTask` max | 11.51 ms |
| DedicatedWorker `RunTask` max | 69.32 ms |
| CppGC max | 7.22 ms |

半屏接近 9 ms，意味着全屏大约翻倍。`flowPrefetch` 的 69 ms 不是“后台就可以
忽略”：它和后续 `flowAdvance` / `flowTile` 共用同一把引擎锁和 worker 队列。

### 1.2 代码证据

| 位置 | 现状 | 影响 |
|---|---|---|
| `Cargo.toml` `[profile.release]` | `opt-level = "z"` | web 的 wasm 按体积优化，不是按速度 |
| `ebook-format::decode_image_scaled` | 先 `decode_image` 全图，再 `downsample_image` | 大图先产生整幅 RGBA，再缩 |
| `RgbaSurface::new` | 每块 tile 分配并填白 | 每块几 MB 的分配/清零 |
| `ebook-font` `RASTER_CACHE_*` | 到上限后 `cache.clear()` | 滚动中可能整批字形重栅格化 |
| `FlowCache::get` | 命中仍 `flow.clone()` | 命中也要克隆整章 flow |
| `shape_run` | 每次建 `scrap` / `starts` 临时 Vec | 排版路径上的分配 |
| `shape_per_char` | 无字体时的逐字兜底，语义正确但慢 | 只应在没有字体时走 |
| `flow_prefetch` | 一次 layout + 多张图 decode，持锁 | 69 ms 级长任务 |
| `flow_tile_with` | `RgbaSurface::new` + `into_rgba` | 每块 tile 的生命周期分配 |
| wasm `parallel` | `layout_parallel` 走串行 | wasm 没有排版并行 |
| `flowTile` C ABI / Asuka | 写 EQP1 文件，再由宿主 mmap | 每块 band 一次文件写 |

## 2. 第一性原理：一帧到底在算什么

以 390×844 @2x 为例：

```text
整屏像素   = 780 × 1688  ≈ 1.32M
半屏像素   ≈ 660k
每个像素   = 4 字节 RGBA
半屏一块   ≈ 2.6MB
```

现在半屏 5–9 ms，约等于 **70–130M 像素/秒** 的有效混合速度。
成熟软件光栅器在 SIMD、字形缓存、裁剪和批量混合下可以高一个数量级；
GPU 更高。也就是说，当前速度不是像素预算的物理上限。

布局侧：

```text
一屏正文 ≈ 几百到几千个字形
首次整章 layout 40–70 ms
```

这意味着十几万字符/秒量级，和 HarfBuzz + 成熟断行器不是一个量级。

图片侧：

```text
4000×6000 RGBA = 96MB
```

先解 96MB，再面积平均缩小，是明确的算法浪费。

## 3. 结构性问题

### 3.1 编译目标不是性能目标

`[profile.release] opt-level = "z"` 是 web 的构建配置。`z` 优先体积，会减少
内联、循环展开和向量化。native 的 `[profile.native]` 是 `opt-level = 3`，所以
同一份代码在 Asuka 和 web 上不是同一种性能。

这不是“调一个参数就 10x”，但它是最底层的开关，必须先量。

### 3.2 软件逐像素，没有 SIMD

`RgbaSurface::blend` 逐像素、逐通道做 `div255`。没有：

- wasm `simd128`
- ARM NEON
- x86 AVX2
- 同色 run 的批量混合

字形也是一枚一枚 `blend_glyph`。成熟光栅器至少会做 4 像素一批、覆盖率批量处理。

### 3.3 字形缓存是“满则全清”

`ebook-font`：

```rust
if cache.len() >= RASTER_CACHE_MAX || bytes > RASTER_CACHE_BYTES {
    cache.clear();
}
```

滚动中一旦越界，缓存整批失效，下一屏重新栅格化。需要 LRU/分代，而不是全清。

### 3.4 布局全量 + clone

- 一章一次排完，没有“只排可见块”。
- `FlowCache` 只有一格，且命中仍 clone 整份 `Flow`。
- `shape_run` 每条 run 建临时 Vec。
- wasm 没有排版并行。

路线 A 需要章高实测，所以不能完全不排版；但可以减少 clone、缓存更多章、
原生并行，并把“量高”和“画可见块”拆开。

### 3.5 图片解码先全图再缩

`decode_image_scaled` 目前：

```rust
let image = decode_image(bytes)?;
Some(downsample_image(&image, max_w, max_h))
```

应该按目标尺寸解码：

- JPEG：DCT scaling（1/2、1/4、1/8）
- PNG：避免整幅 RGBA 后再复制
- 缓存键已经是 `(src, target_w, target_h)`，方向正确

### 3.6 每块 tile 重新分配

`flow_tile_with` 每块：

```rust
let mut surface = RgbaSurface::new(width, rows);
...
Bitmap { rgba: surface.into_rgba() }
```

`into_rgba` 已经是零拷贝，但 `new` 仍然分配并填白整块。需要 surface pool 或
`flow_tile_into(&mut [u8])`。

### 3.7 单锁、长任务

`flow_prefetch` 可能一次完成整章 layout + 多张图解码。  
即使总时间降到 15ms，也会阻塞后续 `flowTile`。需要把 prefetch 切片、可取消、
并让当前视口优先。

### 3.8 ABI / 呈现拷贝

- web：wasm `Vec<u8>` 到 JS，再 `putImageData`，整块像素跨边界复制。
- Asuka：`EQP1` 文件写入，再 mmap 给 `BookPage`。

engine 快 10 倍，不代表这段拷贝快 10 倍。需要单独测量“准备像素”和“上屏”。

## 4. 目标预算

以低端 60Hz 设备为主目标，同时保留 120Hz 余量：

| 项目 | 目标 |
|---|---:|
| 全屏 `flowTile` p99 | ≤ 5 ms |
| 半屏 `flowTile` p99 | ≤ 3 ms |
| 普通章首次 layout | ≤ 15 ms |
| 大图 decode（目标尺寸） | ≤ 8 ms |
| 单次 prefetch | ≤ 8 ms |
| 主线程长任务 | 0 个 > 16 ms |

这些数字是工程目标，不是承诺。先量内部阶段，再按数据调整。

## 5. 优化顺序

### P0：先有内部计时

当前 trace 只有 RPC 总时长，不知道 69ms 里 layout / decode / raster / copy 各占
多少。先在 engine 内部记录：

```text
chapter layout
image decode
band raster
surface allocation
copy / ABI
```

没有这张表，后面所有优化都是猜。

### P1：不换架构的 2–4x

1. web 用 `opt-level = 3` 做一次对比构建，记录 gzip 体积和 p99。
2. 图片按目标尺寸解码，去掉“全图再缩”。
3. tile surface 复用，避免每块分配/填白。
4. 字形缓存改 LRU，不要满了全清。
5. 去掉布局路径上不必要的 clone / 临时 Vec。

### P2：算法和并行，再 2–3x

1. 增量布局 / 只排可见块（与路线 A 的章挂载配合）。
2. glyph atlas + SIMD 混合。
3. layout / decode / raster 分阶段，缩短锁持有时间。
4. 原生多线程光栅；wasm 视线程/SharedArrayBuffer 条件再评估。

### P3：换渲染模型，才可能真正 10x

1. GPU（WebGL / WebGPU / Skia）。
2. 或平台文本层（`docs/scroll.md` 的路线 B）。
3. 或至少按脏矩形增量合成，而不是整块重画。

## 6. 验收

在 `scripts/bench.sh` / `xtask bench` 里补：

```text
flow_tile_half_1080p
flow_tile_full_1080p
layout_flow_chapter_10k
decode_jpeg_4000x6000_scaled
```

同时保留浏览器 trace 作为端到端证据：

- `flowTile` p99 / max
- `flowPrefetch` max
- 主线程和 worker 的 > 16ms 长任务数
- 滚动期间的 `putImageData` / 文件写入次数

性能改动必须同时满足：

1. 像素/golden 不回归；
2. native 与 wasm parity 不回归；
3. 体积预算仍可解释；
4. 低端设备上 p99 变好，而不是只让平均值变好。

## 7. 不做什么

- 不为了性能把 Engine 重新变成持有滚动位置/页号的会话。
- 不用 host 的沉降门、方向性余量、按 y 重命名去掩盖 engine 的固定成本。
- 不在没有内部计时的情况下同时改 layout、decode、raster。
- 不把“平均值变快”当作“低端设备不卡”。

## 8. 和 Flow / 路线 A 的关系

性能优化和滚动模型是两条独立的线：

```text
Flow / 路线 A：决定“谁持有位置、怎么挂章、怎么保证几何稳定”
性能：决定“画一块、排一章、解一张图到底要多久”
```

路线 A 仍然值得做，因为在线书/流式内容需要按章挂载。  
但路线 A 不会自动让 engine 变快；engine 变快也不会自动让位置模型正确。

两件事分开做，一次只改一条线。
