/* ebook_abi.h — ebook-engine 的 C ABI。
 *
 * 手写声明，与 `crates/ebook-abi/src` 下的 `pub extern "C" fn` 一一对应：
 * `tests/header.rs` 会扫 Rust 源码里的 `pub extern "C" fn`，这里漏一个、
 * 或者参数形状对不上，测试就红。CI 的 release 资产（`libebook_abi.a`）就是
 * 按这份头文件链接的。
 *
 * 两个面：
 *
 *   1. postcard 面 —— `eb_open` / `eb_request` / `eb_close`。一条入口收发
 *      `Request`/`Response` 枚举（postcard 编码，schema 见
 *      `crates/ebook-abi/src/protocol.rs`）。适合能读返回缓冲区的宿主（cgo、
 *      Swift、Rust）。
 *   2. 标量面 —— `eb_plain_*`。参数与结果都是标量/字符串/结构体；像素与封面
 *      既可以写文件，也可以走 `_bytes` 直接拿内存。适合只能拿 `Pointer` 不读
 *      内存的宿主（Asuka 的 `extern`，JNI 的薄包装）。
 *
 * 两个面共用的约定：
 *
 *   - **panic 不出边界**。所有入口 `catch_unwind`；panic 变成 `Error` 响应或
 *     负返回值，不会让进程 abort。因此 native 构建必须是 `panic = "unwind"`
 *     （cargo 的 `native` profile 已经这么配）。
 *   - **缓冲区归调用方**。`eb_alloc` / `eb_request` 返回的指针必须
 *     `eb_free(ptr, len)`。
 *   - **返回的 `const char *` 归库**，不要 free。有效期内是 NUL 结尾的 UTF-8：
 *       * `eb_version` / `eb_plain_version`：进程生命周期
 *       * `eb_plain_last_error` / `eb_last_error`：只增不减，旧指针不会失效
 *       * 其余 `eb_plain_*` 字符串：存在句柄自己的池里，直到 `eb_plain_close`
 *   - **选区归调用方**：`eb_plain_view_select` 返回 `EbViewSelection *`，用完必须
 *     `eb_plain_view_selection_free`；快照之间互不覆盖。
 *   - **句柄是不透明指针**：`eb_open` / `eb_plain_open` 返回 `EbEngine *`，
 *     失败返回 NULL。句柄关闭后不得再使用；其余入口对 NULL 返回 0 / `-1` /
 *     空串 / `ok == 0` 的结构体，不 panic。
 *   - **线程**：句柄内部互斥；任意线程调用安全，同一本书上的调用串行化。
 */

#ifndef EBOOK_ABI_H
#define EBOOK_ABI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ---------------------------------------------------------------- 版本 */

/* 结构布局版本，对应 `ebook_abi::ABI_VERSION`。任何 `repr(C)` 结构体加字段、
 * 改字段顺序或改既有函数签名都会 +1。宿主启动时：
 *
 *     if (eb_abi_version() != EB_ABI_VERSION) { 拒绝加载 }
 *
 * 只新增函数不算破坏性变更。 */
#define EB_ABI_VERSION 8

/* `eb_plain_view_tile` 的回值：画到一半宿主换了代（见
 * `eb_plain_view_cancel`），这块位置已经没人要，未落盘。不当错误处理。 */
#define EB_VIEW_CANCELLED (-3)

/* `eb_struct_size` 的 kind。宿主可用它做二次校验（头文件与库同源）。 */
#define EB_STRUCT_PAGE_INFO 1
#define EB_STRUCT_LOC 2
#define EB_STRUCT_LINK 4
#define EB_STRUCT_VIEW_POS 5
#define EB_STRUCT_VIEW_CHAPTER 6
#define EB_STRUCT_METADATA 7
#define EB_STRUCT_IMAGE_INFO 8
#define EB_STRUCT_LAYOUT_OPTIONS 9
#define EB_STRUCT_VIEW_TILE_OPTIONS 10
#define EB_STRUCT_VIEW_HIT 12
#define EB_STRUCT_LOCATOR 13
#define EB_STRUCT_LOCATOR_RANGE 14
#define EB_STRUCT_VIEW_SELECTION_RECT 15
#define EB_STRUCT_VIEW_SELECTION 16

/* `eb_plain_capabilities` 的位。 */
#define EB_CAP_EPUB 1u
#define EB_CAP_TXT 2u
#define EB_CAP_STREAM 4u
#define EB_CAP_IMAGES 8u
#define EB_CAP_FONTS 16u

/* 库版本串，如 "ebook-abi 0.2.1"。静态内存，永不失效。 */
const char *eb_version(void);
/* 结构布局版本；应与 EB_ABI_VERSION 相等。 */
uint32_t eb_abi_version(void);
/* 第 kind 个 `repr(C)` 结构体的字节数；未知 kind 返回 0。 */
size_t eb_struct_size(uint32_t kind);

/* ---------------------------------------------------------------- 缓冲区 */

/* 分配 len 字节交给宿主写请求；len 为 0 返回 NULL。 */
uint8_t *eb_alloc(size_t len);
/* 释放 eb_alloc / eb_request 返回的缓冲区。len 必须与当初一致。 */
void eb_free(uint8_t *ptr, size_t len);

/* ---------------------------------------------------------------- postcard 面 */

/* 不透明句柄，内部是 `Mutex<Engine>`。 */
typedef struct EbEngine EbEngine;

/* 窗口会话：列 + 帧缓存。不拥有书；每个调用把 EbEngine * 一起传进来。
 * 用 eb_plain_session_new 建，eb_plain_session_free 释放。 */
typedef struct EbSession EbSession;

/* 打开一本书（EPUB 或纯文本，按魔数识别）。失败返回 NULL，原因见
 * eb_last_error。`name` 可以为 NULL。 */
EbEngine *eb_open(const uint8_t *bytes, size_t len, const char *name);
/* 关掉并释放句柄；只能关一次。 */
void eb_close(EbEngine *engine);

/* 上次打开失败的细节（UTF-8，**不带**结尾 0；`*len` 是字节数）。
 * 空串表示没有错误。错误串只增不减，旧指针不会失效；不要 free。 */
const uint8_t *eb_last_error(size_t *len);

/* 收一个 postcard `Request`，回一个 postcard `Response`。
 *
 * 返回的缓冲区用 eb_free 释放；`*out_len == 0` 时返回 NULL（只有请求本身
 * 不是合法 postcard 才会发生——业务错误也会编码成 `Response::Error`）。
 *
 * 线格式（postcard 是 varint 长度前缀 + 字段顺序，不含字段名）：
 *
 *   Request   前 16 个是 Layout / Bitmap / Hit / LinkAt / Selection /
 *             Progress / FragmentLine / ResolveLink / RegisterFont /
 *             RegisterFontFace / BaseFontSize / Metadata / Toc / Pages /
 *             Limits / Ping；之后是连续滚动和流式章节，Spine / Fonts 追加在
 *             枚举末尾
 *   Response  Ok / Pong / Metadata / Toc / Pages / Bitmap / Hit / Link /
 *             Selection / Progress / Line / Target / Font / Number / Error，
 *             滚动响应追加在后面；Spine / Fonts 追加在枚举末尾
 *
 * 字段类型与顺序见 `crates/ebook-abi/src/protocol.rs`；同一份 schema 也被
 * `tests/ffi.rs` 逐字段走一遍。标量面能做的事这里都能做（还多一个
 * `Selection` 的矩形数组），选它只是宿主能不能读内存的区别。 */
uint8_t *eb_request(EbEngine *engine, const uint8_t *req, size_t len, size_t *out_len);

/* ---------------------------------------------------------------- 标量面 */

/* 一页的元数据。按值回传，所以是 `repr(C)`。
 * width/height 是内容盒（视口减留白），不含留白。 */
typedef struct EbPageInfo {
  int32_t ok;        /* 1 有，0 没有 */
  uint32_t count;    /* 本章总页数 */
  float start;       /* 页顶在章内流坐标里的位置 */
  float width;
  float height;
  float progress;    /* 本章内进度 0..1 */
} EbPageInfo;

/* 文本位置。page == -1 表示没有。 */
typedef struct EbLoc {
  int32_t page;
  uint32_t line;
  uint32_t byte;
  float progress;    /* 全书进度 0..1（-1 未知） */
} EbLoc;

/* 链接解析结果。ok == 0 表示解不出。外部链接也算解出（external == 1）。
 * fragment 指向句柄字符串池（不带 '#'），在 eb_plain_close 前有效。 */
typedef struct EbLink {
  int32_t ok;
  int32_t spine;          /* -1：不在阅读顺序里 */
  int32_t external;       /* 1 外部链接，0 书内 */
  const char *fragment;   /* 没有 fragment 时是空串 */
} EbLink;

/* 连续滚动的位置：章 + 章内流坐标（点）。 */
typedef struct EbViewPos {
  uint32_t spine;
  float y;
} EbViewPos;

/* 连续滚动的一章。estimated == 0 时 height 是实测值。 */
typedef struct EbViewChapter {
  int32_t ok;
  uint32_t spine;
  float height;
  int32_t estimated;   /* 1 估计值，0 实测值 */
} EbViewChapter;

/* 会话帧里的一块瓦片。rgba 指向会话缓存中的像素，只在这一帧 free 之前有效。 */
typedef struct EbSessionTile {
  uint64_t key;           /* 像素身份；换主题/字号/视口/正文后变 */
  uint32_t spine;
  uint32_t width;         /* 像素宽 */
  uint32_t height;        /* 像素高 */
  float y;                /* 章内坐标 */
  float top;              /* 列坐标 */
  float points_height;    /* 点高 */
  const uint8_t *rgba;    /* width * height * 4 字节 RGBA8 */
  size_t len;
} EbSessionTile;

/* 一帧：视口顶边、列总高、瓦片数组。由 eb_plain_session_frame 分配，
 * 用完 eb_plain_session_frame_free。 */
typedef struct EbSessionFrame {
  float offset;           /* 扩列后可能比请求的大；宿主以它为准 */
  float content_height;   /* 已挂载窗口的总高 */
  float viewport_height;
  uint64_t generation;    /* 每帧加一，丢掉晚到的旧帧 */
  uint64_t revision;      /* 像素身份版本 */
  uint32_t tile_count;
  const EbSessionTile *tiles;
} EbSessionFrame;

/* 稳定位置：章 + 文本节点 + 节点内字节偏移。 */
typedef struct EbLocator {
  uint32_t spine;
  uint32_t node;
  uint32_t offset;
} EbLocator;

/* 稳定区间。ok == 0 表示两端没有都解出来。 */
typedef struct EbLocatorRange {
  int32_t ok;
  EbLocator start;
  EbLocator end;
} EbLocatorRange;

/* 跨章选区的一段矩形：spine 指明贴到哪一章，坐标是该章的章内流坐标。 */
typedef struct EbViewSelectionRect {
  uint32_t spine;
  float x;
  float y;
  float w;
  float h;
} EbViewSelectionRect;

/* 跨章选区快照：两个稳定端点 + 扁平矩形 + 原文。
 * 由 eb_plain_view_select 分配，调用方必须 eb_plain_view_selection_free。 */
typedef struct EbViewSelection {
  int32_t ok;
  EbLocator start;
  EbLocator end;
  const EbViewSelectionRect *rects;
  uint32_t rect_count;
  const char *text;
} EbViewSelection;

/* 连续滚动的命中。ok == 0 表示没有命中。 */
typedef struct EbViewHit {
  int32_t ok;
  uint32_t spine;
  uint32_t line;       /* 全章行号 */
  uint32_t byte;       /* 行内字节偏移 */
  float y;             /* 该行行盒顶边在章内流坐标里的位置 */
  uint32_t node;       /* 稳定 locator：文本节点 */
  uint32_t offset;     /* 稳定 locator：节点内字节偏移 */
} EbViewHit;

/* 一次取齐的书目。字符串属于句柄，在 eb_plain_close 前一直有效。 */
typedef struct EbMetadata {
  int32_t ok;              /* 1 有，0 句柄无效 */
  uint32_t creator_count;  /* eb_plain_creator_at 的范围 */
  const char *title;
  const char *creator;     /* 第一作者；等价于 creator_at(0) */
  const char *language;
  const char *publisher;
  const char *identifier;
  const char *date;
  const char *description;
  const char *cover_href;
} EbMetadata;

/* 当前章的一张图片。id 就是 image_full_write / image_full_bytes 的入参。 */
typedef struct EbImageInfo {
  int32_t ok;
  uint32_t id;
  uint32_t width;          /* 固有尺寸；读不出时 0 */
  uint32_t height;
  const char *mime;
  const char *src;         /* 归档内路径 */
  const char *alt;
} EbImageInfo;

/* 排版参数。size 填 sizeof(EbLayoutOptions)，version 填
 * EB_LAYOUT_OPTIONS_VERSION；以后加字段只增大 size。 */
typedef struct EbLayoutOptions {
  uint32_t size;
  uint32_t version;
  uint32_t spine;
  float width;
  float height;
  float top;
  float right;
  float bottom;
  float left;
  float font_scale;
  float line_scale;
  float letter_px;
  float word_px;
  uint32_t align;
  /* 三个文本政策的三态位，每个两位：0 跟随原书、1 开、2 关。
   * 位 0-1 标点挤压（text-spacing-trim），位 2-3 行末标点悬挂
   * （hanging-punctuation），位 4-5 中西文自动间距（text-autospace）。
   * 0 = 全跟随原书：书里的 CSS 说什么就是什么，没写就是关。 */
  uint32_t text_rules;
  /* 版式档案：0 跟随本书（按 dc:language / 猜出来的语言），1 通用，
   * 2 简体中文。选档案不动书的 lang，`locl` 之类的字形选择仍随书。 */
  uint32_t profile;
} EbLayoutOptions;

#define EB_LAYOUT_OPTIONS_VERSION 2

/* 画一屏 view。pos 是视口顶边，height 是视口高（点）。 */
typedef struct EbViewTileOptions {
  uint32_t size;
  uint32_t version;
  EbViewPos pos;
  float height;        /* 视口高，点 */
  float scale;         /* 设备像素比 */
  uint32_t ink;        /* 0xRRGGBBAA；0 = 不修正 */
  uint32_t paper;      /* 0 = 白纸 */
  bool bold;
  bool skip_images;    /* 只画字，图片留纸色 */
} EbViewTileOptions;

#define EB_VIEW_TILE_OPTIONS_VERSION 1


/* 标量面的版本检查（与上面两个同义，只是给不用 postcard 面的宿主）。 */
const char *eb_plain_version(void);
uint32_t eb_plain_abi_version(void);

/* 最近一次失败的原因（NUL 结尾，"" 没有）。错误串只增不减，旧指针不会失效。 */
const char *eb_plain_last_error(void);

/* 打开一本书，返回句柄；失败 NULL，原因见 eb_plain_last_error。 */
EbEngine *eb_plain_open(const uint8_t *data, size_t len, const char *name);
/* 关掉并释放句柄。0 好，-1 空句柄。关闭后不得再使用这个指针。 */
int32_t eb_plain_close(EbEngine *engine);

/* postcard 面：新建空书（流式章节），返回与 eb_open 相同的句柄；失败 NULL。 */
EbEngine *eb_engine_new_book(const char *title);

/* ---- 章节流（在线书源，G-26） ----
 *
 * 不传整本字节：先 eb_plain_new_book，再逐章 append/replace。
 * 章节版本（rev）在 append/replace 后变化，宿主用它做页位图的缓存键。 */
EbEngine *eb_plain_new_book(const char *title);     /* 失败 NULL */
/* 返回新章数（>= 1）；-1 句柄/参数错；-2 不是流式书/空文本/超单章上限。 */
int32_t eb_plain_append_chapter(EbEngine *engine, const char *title, const char *text);
/* 0 成功；-1 句柄/参数错；-2 越界/空文本/超限。 */
int32_t eb_plain_replace_chapter(EbEngine *engine, uint32_t spine, const char *title, const char *text);
/* 0 成功；-1 句柄错；-2 不是流式书。 */
int32_t eb_plain_clear_chapters(EbEngine *engine);
/* 内容版本；0 表示没有这一章或不是流式书。 */
uint64_t eb_plain_chapter_rev(EbEngine *engine, uint32_t spine);

/* ---- 高度索引持久化 ----
 *
 * 键是书指纹 + 视口 + 样式 + 字体版本；键或章数不匹配时 read 返回 0。 */
/* 写入字节数；-1 没有滚动会话/句柄错；-3 写失败。 */
int32_t eb_plain_view_index_write(EbEngine *engine, const char *path);
/* 1 成功；0 不匹配/不可读；-1 句柄/参数错。 */
int32_t eb_plain_view_index_read(EbEngine *engine, const char *path);

/* ---- 能力 ---- */

/* 当前后端的能力位（EB_CAP_*）。 */
uint32_t eb_plain_capabilities(EbEngine *engine);

/* ---- 书目 ---- */

/* 一次取齐 metadata；比逐个 getter 少很多往返。 */
EbMetadata eb_plain_metadata(EbEngine *engine);

/* 单字段 getter 保留，适合只缺一个字段的宿主。 */
const char *eb_plain_title(EbEngine *engine);        /* "" 没有 */
const char *eb_plain_language(EbEngine *engine);     /* dc:language，退回 lang */
const char *eb_plain_creator(EbEngine *engine);      /* 第一作者 */
uint32_t eb_plain_creator_count(EbEngine *engine);   /* 多作者 */
const char *eb_plain_creator_at(EbEngine *engine, uint32_t index);
const char *eb_plain_publisher(EbEngine *engine);
const char *eb_plain_identifier(EbEngine *engine);   /* 通常是 ISBN/UUID */
const char *eb_plain_date(EbEngine *engine);         /* 原始字符串，不解析 */
const char *eb_plain_description(EbEngine *engine);
const char *eb_plain_cover_href(EbEngine *engine);   /* 归档内路径，"" 没有 */

/* ---- 封面 ----
 *
 * 封面字节只走文件：宿主给路径，库写 PNG/JPEG 原始字节。
 * 扩展名/解码方式由 eb_plain_cover_mime 决定。 */
const char *eb_plain_cover_mime(EbEngine *engine);              /* "image/png" / "" */
size_t eb_plain_cover_len(EbEngine *engine);                    /* 0 没有封面 */
int32_t eb_plain_cover_write(EbEngine *engine, const char *path); /* 0 好，-1 没有，-3 写失败 */

/* ---- 阅读顺序（spine）---- */

uint32_t eb_plain_spine_count(EbEngine *engine);
const char *eb_plain_spine_href(EbEngine *engine, uint32_t index);        /* 归档内路径 */
const char *eb_plain_spine_id(EbEngine *engine, uint32_t index);          /* manifest id */
const char *eb_plain_spine_media_type(EbEngine *engine, uint32_t index);
int32_t eb_plain_spine_linear(EbEngine *engine, uint32_t index);          /* 1 在阅读顺序里 */
/* ---- 目录（TOC）---- */

uint32_t eb_plain_toc_count(EbEngine *engine);
const char *eb_plain_toc_title(EbEngine *engine, uint32_t index);
const char *eb_plain_toc_href(EbEngine *engine, uint32_t index);      /* 不含 fragment */
const char *eb_plain_toc_fragment(EbEngine *engine, uint32_t index);  /* 不带 '#'，"" 没有 */
int32_t eb_plain_toc_spine(EbEngine *engine, uint32_t index);         /* -1 不在阅读顺序里 */
uint32_t eb_plain_toc_depth(EbEngine *engine, uint32_t index);        /* 0 起算 */

/* ---- 字体 ----
 *
 * 排版前至少注册一个字体；没有字体时页照样出，但位图上没有字。
 * 返回字体 id（>= 0）；-1 句柄/参数错，-2 字体解析失败。 */
int32_t eb_plain_register_font(EbEngine *engine, const uint8_t *bytes, size_t len);
/* 注册字体集合（TTC/OTC）里的第 index 个面，先注册整份文件。 */
int32_t eb_plain_register_font_face(EbEngine *engine, uint32_t index);
uint32_t eb_plain_font_count(EbEngine *engine);

/* ---- 像素 ----
 *
 * 位图格式（`_raw` 落盘、`_bytes` 返回）：
 *
 *   "EQP1" | u32le width | u32le height | width*height*4 bytes RGBA8
 *
 * 行优先，直通 alpha（非预乘）。`scale` 是设备像素比，`ink`/`paper` 是
 * 0xRRGGBBAA 主题色（0 = 不修正 / 白纸），`bold` 全局加粗。`ink` 只替换
 * 默认字色（正文主导色），书里显式写的链接色/强调色保留。
 */

/* ---- 连续滚动（view）----
 *
 * 位置是 (spine, y) 的章内坐标，不是全书 y。全书总高只用于滚动条，且明确
 * 是估计值。开始后所有 view_* 调用都用 EbViewPos；宿主不再维护“章节 top 表”。
 *
 * 约定：width/height 是**整框**（滚动容器/页面的完整尺寸），top/right/
 * bottom/left 是这个框里的四边距。引擎自己用 height - top - bottom 得到正文
 * 高度；宿主不要把上下边距先减掉再把 top/bottom 传 0。左右边距始终是正文
 * 栏宽的一部分。 */
/* 开始滚动会话；回章节数（> 0），出错为负。 */
int32_t eb_plain_view_begin(EbEngine *engine, const EbLayoutOptions *options);
uint32_t eb_plain_view_chapter_count(EbEngine *engine);
/* 这次 view 的排版输入指纹（字号/行距/字距/词距/对齐/禁则/档案、视口、
 * 四边距、字体集合）。同输入同串，任何输入变了串就变。指针归句柄字符串池，
 * eb_plain_close 前有效；还没 begin 时是空串。直接拼进页/带子文件名。 */
const char *eb_plain_view_fingerprint(EbEngine *engine);
/* 实测一章的内容高度。ok == 0 表示下标越界或这一章排不出来。 */
EbViewChapter eb_plain_view_chapter(EbEngine *engine, uint32_t spine);
/* 估计一章的高度；不排版。 */
EbViewChapter eb_plain_view_estimate(EbEngine *engine, uint32_t spine);
/* 全书估计总高（滚动条 contentSize）；不排整本书。 */
float eb_plain_view_total_estimate(EbEngine *engine);
/* 位置 + 步进（点）→ 新位置。 */
EbViewPos eb_plain_view_advance(EbEngine *engine, EbViewPos pos, float dy);
/* 行号 → 位置（行盒顶边）；spine == UINT32_MAX 表示没有。 */
EbViewPos eb_plain_view_line(EbEngine *engine, uint32_t spine, uint32_t line);
/* "#fragment" → 位置；spine == UINT32_MAX 表示没有。 */
EbViewPos eb_plain_view_anchor(EbEngine *engine, uint32_t spine, const char *fragment);
/* "#fragment" → 行号；-1 表示没有这个锚点或行。 */
int32_t eb_plain_view_fragment_line(EbEngine *engine, uint32_t spine,
                                    const char *fragment);
/* 位置 + 视口内点 → 原文位置。 */
EbViewHit eb_plain_view_hit(EbEngine *engine, EbViewPos pos, float x, float viewport_y);
/* 位置 → 全书进度 0..1。这是**全书估计值**：依赖未量章的估计高度，只用于
 * 进度条/滚动条。 */
float eb_plain_view_progress(EbEngine *engine, EbViewPos pos);
/* 章内进度 0..1：只依赖这一章的排版，别的章量没量都不影响。
 * 只用于显示，不是可持久化的位置：排版/字号/边距一变它就会变；宿主保存
 * 阅读位置仍然只存 locator。 */
float eb_plain_view_chapter_progress(EbEngine *engine, uint32_t spine, float y);
/* 位置 + 视口内点 → 链接地址（"" 没有）。分页与滚动共用。 */
const char *eb_plain_view_link_at(EbEngine *engine, EbViewPos pos, float x,
                                  float viewport_y);
/* 在 `spine` 章的上下文里解析书内链接；ok == 0 表示解不出。 */
EbLink eb_plain_view_resolve_link(EbEngine *engine, uint32_t spine, const char *href);
/* 一章在统一视口里的页数；0 表示句柄无效或没有这一章。 */
uint32_t eb_plain_view_page_count(EbEngine *engine, uint32_t spine);
/* 一章里一页的元数据（start 是页顶在章内流坐标里的位置）。 */
EbPageInfo eb_plain_view_page_info(EbEngine *engine, uint32_t spine, uint32_t page);
/* 章内流坐标 y 落在哪一页；y < 0 当 0，y >= 章高当最后一页，页边界
 * （y == start）属于该页。无章/失败返回 UINT32_MAX。 */
uint32_t eb_plain_view_page_at(EbEngine *engine, uint32_t spine, float y);
/* 一章里一页的位图，格式见上面“像素”。 */
int32_t eb_plain_view_page_raw(EbEngine *engine, uint32_t spine, uint32_t page,
                               float scale, uint32_t ink, uint32_t paper, bool bold,
                               const char *path);
typedef struct EbPagePixels {
  int32_t ok;
  uint32_t width;
  uint32_t height;
} EbPagePixels;

EbPagePixels eb_plain_view_page_size(EbEngine *engine, uint32_t spine, uint32_t page,
                                     float scale);
int32_t eb_plain_view_page_into(EbEngine *engine, uint32_t spine, uint32_t page,
                               float scale, uint32_t ink, uint32_t paper, bool bold,
                               uint8_t *out, size_t out_len,
                               uint32_t *out_width, uint32_t *out_height);
/* 行号 + 行内字节 → 稳定 locator；spine == UINT32_MAX 表示没有。 */
EbLocator eb_plain_view_locator(EbEngine *engine, uint32_t spine, uint32_t line,
                                uint32_t byte);
/* 稳定 locator → 当前排版里的行/字节；page == -1 表示解不出。 */
EbLoc eb_plain_view_locate(EbEngine *engine, EbLocator locator);
/* 两个行内位置 → 稳定区间；ok == 0 表示端点解不出。 */
EbLocatorRange eb_plain_view_locator_range(EbEngine *engine, uint32_t spine,
                                           EbLoc a, EbLoc b);
/* 一行的原文；没有这一行时返回空串。指针属于句柄字符串池。 */
const char *eb_plain_view_line_text(EbEngine *engine, uint32_t spine, uint32_t line);
/* 两个稳定 locator → 跨章选区；NULL 表示端点越界/选区为空/句柄无效。
 * 快照由 eb_plain_view_select 分配，用完 eb_plain_view_selection_free。 */
EbViewSelection *eb_plain_view_select(EbEngine *engine, EbLocator a, EbLocator b);
/* 释放 eb_plain_view_select 返回的快照。 */
void eb_plain_view_selection_free(EbViewSelection *selection);
/* 画一屏 view，写成 EQP1。回 0 成功，-1 句柄/路径错，-2 画不出来，
 * EB_VIEW_CANCELLED 被取消（未落盘）。
 *
 * 可以分两次画同一块：先 skip_images = true 上一次屏（只有字，几毫秒），
 * 再把图解码好、skip_images = false 重画一次。 */
int32_t eb_plain_view_tile(EbEngine *engine, const EbViewTileOptions *options,
                           const char *path);
/* 同上，但把 EQP1 字节交给宿主；用 eb_free(ptr, *out_len) 释放。 */
uint8_t *eb_plain_view_tile_bytes(EbEngine *engine, const EbViewTileOptions *options,
                                  size_t *out_len);
/* 画面换代：正在画的那一块在解下一张图之前停下。不取引擎锁。 */
void eb_plain_view_cancel(EbEngine *engine);

/* 预热这一块里的图片：按与 tile 相同的窗口解码进图片缓存，一个像素都不画。
 * 回这次真解了几张（没有图的块返回 0），-1 句柄/参数错。
 *
 * 宿主用它把「图」从「字」里分出来：先 skip_images 画字（几毫秒），再在
 * 读者走到之前调用这里把图解码好，走到时那块只剩 blit。可以重复调用；
 * 已经在缓存里的图不重复解码，返回 0。 */
int32_t eb_plain_view_prefetch(EbEngine *engine, EbViewPos pos, float height, float scale);

/* ---- 窗口会话 ----
 *
 * 宿主只保留滚动位置和手势：列（挂哪些章、章顶、总高）、帧缓存和向上扩列
 * 的偏移校正都在会话里。远跳用 open 重开一列；平常滚动用 scroll_to/scroll_by。
 * 帧里的像素在会话缓存里，只在这一帧 free 之前有效。
 */
EbSession *eb_plain_session_new(const EbLayoutOptions *options);
void eb_plain_session_free(EbSession *session);
int32_t eb_plain_session_open(EbSession *session, EbEngine *engine, EbViewPos pos);
int32_t eb_plain_session_scroll_to(EbSession *session, EbEngine *engine, float offset);
int32_t eb_plain_session_scroll_by(EbSession *session, EbEngine *engine, float dy);
int32_t eb_plain_session_content_changed(EbSession *session, EbEngine *engine);
int32_t eb_plain_session_set_view(EbSession *session, EbEngine *engine,
                                  const EbLayoutOptions *options);
int32_t eb_plain_session_set_theme(EbSession *session, uint32_t ink, uint32_t paper,
                                   bool bold);
int32_t eb_plain_session_set_scale(EbSession *session, float scale);
int32_t eb_plain_session_set_tile_height(EbSession *session, float height);
int32_t eb_plain_session_set_cache_limit(EbSession *session, size_t bytes);
/* 视口顶边的章内位置；spine == UINT32_MAX 表示还没有位置。 */
EbViewPos eb_plain_session_position(EbSession *session);
float eb_plain_session_offset(EbSession *session);
float eb_plain_session_content_height(EbSession *session);
float eb_plain_session_viewport_height(EbSession *session);
float eb_plain_session_chapter_top(EbSession *session, uint32_t spine);
float eb_plain_session_chapter_height(EbSession *session, uint32_t spine);
uint32_t eb_plain_session_last_spine(EbSession *session);
EbSessionFrame *eb_plain_session_frame(EbSession *session, EbEngine *engine,
                                       bool skip_images);
/* 画一眼 `offset` 处的帧，不动会话的位置：宿主拿它预取手指还没走到的块。
 * 帧的形状和 eb_plain_session_frame 一样；列可能为此挂上新的章。 */
EbSessionFrame *eb_plain_session_frame_at(EbSession *session, EbEngine *engine,
                                          float offset, bool skip_images);
void eb_plain_session_frame_free(EbSessionFrame *frame);

/* 资源上限：单页像素与书级图片缓存（解码后的 RGBA 字节数）。
 * 默认 4096×4096 / 24 MiB。0 好，-1 句柄无效。 */
int32_t eb_plain_set_limits(EbEngine *engine, uint64_t max_page_pixels, uint64_t image_cache_bytes);

/* 释放可再生的缓存（跨章 IR、断行缓存、图片 RGBA、字体位图），保留当前页。
 * 0 好，-1 句柄无效。 */
int32_t eb_plain_trim_memory(EbEngine *engine);
/* 当前缓存占用的近似字节数；0 表示句柄无效或没有缓存。 */
uint64_t eb_plain_memory_bytes(EbEngine *engine);

/* ---- 图片 ---- */

/* 一章的图片数；下标就是 image_id。 */
uint32_t eb_plain_view_image_count(EbEngine *engine, uint32_t spine);
/* 第 index 张图片的元数据；ok == 0 表示越界/没排版。 */
EbImageInfo eb_plain_view_image_info(EbEngine *engine, uint32_t spine, uint32_t index);

/* 一章一张图片的原分辨率 RGBA，写成 EQP1 文件（点击查看原图用）。
 * 0 好，-1 图片不存在，-3 写失败。 */
int32_t eb_plain_view_image_full_write(EbEngine *engine, uint32_t spine,
                                       uint32_t image_id, const char *path);
/* 同上，但返回 EQP1 字节；用 eb_free(ptr, len) 释放。 */
uint8_t *eb_plain_view_image_full_bytes(EbEngine *engine, uint32_t spine,
                                        uint32_t image_id, size_t *out_len);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* EBOOK_ABI_H */
