// 阅读页：把最近一次 IR 画到 canvas，并维护章节/页码/目录/字体/进度。
//
// 这个模块只面向已经打开的书。书架视图、导入与持久化由 app.js / library.js
// 负责；这里通过 options.store 读写进度和字体缓存，方便测试替换。

import { createEngine } from "./engine-client.js";
import { createSelection } from "./selection.js";
import { decodeText } from "./text.js";
import { collectImageIds, drawFlowWindow, drawPage } from "./layout-render.js";

const PAGE_W = 720;
const PAGE_H = 960;
// 翻页动画：淡入淡出 / 跟手滑动。
const FADE_MS = 180;
const SLIDE_MS = 240;
const SLIDE_EASE = "cubic-bezier(0.22,0.61,0.36,1)";
const SWIPE_COMMIT_RATIO = 0.22;

const NARROW = typeof window !== "undefined" && (window.innerWidth || 1200) < 700;

export const DEFAULT_SETTINGS = {
  // 真实字号，单位 CSS px；页面容器不随字号变化。
  fontSize: 18,
  bold: false,
  lineHeight: 1.5,
  letterSpacing: 0,
  // 手机默认留白小一些，避免 390px 宽只剩十几个汉字；桌面保持较松的页边距。
  margin: NARROW ? 30 : 48,
  align: "book",
  theme: "light",
  animation: "slide",
  // paged: 一章排成多页；scroll: 全书连续滚动，位置是 (spine, y)。
  mode: "paged",
};

const ALIGN_CODES = { book: 0, start: 1, center: 2, end: 3, justify: 4 };
// 引擎页元数据每页 9 个 f32：w,h,left,right,top,bottom,line_start,line_len,progress。
const PAGE_META_STRIDE = 10;
const ALIGNS = Object.keys(ALIGN_CODES);

function element(id) {
  return document.getElementById(id);
}

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

function toBytes(value) {
  if (!value) {
    return null;
  }
  if (value instanceof Uint8Array) {
    return value;
  }
  if (value instanceof ArrayBuffer) {
    return new Uint8Array(value);
  }
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  return new Uint8Array(value);
}

function splitHref(href) {
  const hash = href.indexOf("#");
  if (hash < 0) {
    return [href, ""];
  }
  return [href.slice(0, hash), href.slice(hash + 1)];
}

export function createReader(options) {
  const store = options.store;
  const onStatus = options.onStatus || (() => {});
  const onSettingsChange = options.onSettingsChange || (() => {});
  const onBack = options.onBack || (() => {});
  const onLoaded = options.onLoaded || (() => {});

  const canvas = element("page");
  // 页面只有一个绘制者（引擎位图），这里只负责把位图放进 #page。
  const ctx = canvas.getContext("2d");
  const canCopy = Boolean(ctx && typeof ctx.drawImage === "function");
  const selectionCanvas = element("selection-layer");
  const selectionCtx = selectionCanvas ? selectionCanvas.getContext("2d") : null;
  const titleEl = element("book-title");
  const metaEl = element("book-meta");
  const statusEl = element("status");
  const labelEl = element("page-label");
  const progressEl = element("progress");
  const prevEl = element("prev");
  const nextEl = element("next");
  const seekEl = element("seek");
  const tocEl = element("toc");
  const tocToggleEl = element("toc-toggle");
  const tocCloseEl = element("toc-close");
  const searchToggleEl = element("search-toggle");
  const searchCloseEl = element("search-close");
  const searchInputEl = element("search-input");
  const searchResultsEl = element("search-results");
  const searchSummaryEl = element("search-summary");
  const settingsToggleEl = element("settings-toggle");
  const settingsCloseEl = element("settings-close");
  const backEl = element("back");
  const themeEl = element("theme");
  const fontSizeEl = element("font-size");
  const fontSizeLabelEl = element("font-size-label");
  const boldEl = element("font-bold");
  const lineHeightEl = element("line-height");
  const lineHeightLabelEl = element("line-height-label");
  const letterSpacingEl = element("letter-spacing");
  const letterSpacingLabelEl = element("letter-spacing-label");
  const alignEl = element("text-align");
  const animationEl = element("page-animation");
  const modeEl = element("reading-mode");
  const marginEl = element("margin");
  const marginLabelEl = element("margin-label");
  const settingsResetEl = element("settings-reset");
  const mainEl = element("reader-main");
  const stageEl = element("reader-stage");
  const backdropEl = element("panel-backdrop");
  const hintEl = element("reader-hint");

  let settings = { ...DEFAULT_SETTINGS, ...(options.settings || {}) };
  let book = null;
  let currentRecord = null;
  let layout = null;
  // 连续流状态：位置是章内 (spine, y)，全书总高只用于进度条。
  let viewSession = null;
  let viewDims = null;
  let pos = { spine: 0, y: 0 };
  let viewPercent = 0;
  let viewChapterHeight = 0;
  let viewToken = 0;
  let viewIrs = new Map();
  let viewTiles = new Map();
  let viewTilePending = new Set();
  let viewPrefetchPending = new Set();
  let viewPrefetchDone = new Set();
  let chapter = 0;
  let page = 0;
  let tocItems = [];
  let layoutToken = 0;
  let layoutDimsUsed = null;
  let baseFontSize = 18;
  let busy = false;
  let progressTimer = 0;
  let chromeTimer = 0;
  let hintTimer = 0;
  // 绘制完全在引擎里：这里只记当前 DPR，用来判定缓存是否还有效。
  let renderDpr = 1;
  let openToken = 0;
  // 翻页动画的临时画布、计时器与当前滑动状态。
  let animationEls = [];
  let animationTimer = 0;
  let animationToken = 0;
  let animating = false;
  let turn = null;
  // 一次翻页从取位图到动画结束：期间不再接受新的翻页请求。
  let turning = false;
  // 页面位图缓存：当前页 ±1 的离屏 canvas，翻页/滑动直接搬图，不再重画字形。
  const pageSnapshots = new Map();
  let prefetchTimer = 0;
  // 全文搜索：输入防抖 + 令牌防止晚到的结果盖掉新查询。
  let searchTimer = 0;
  let searchToken = 0;
  // 引擎在 worker 里：开书、字体、排版、光栅、查询都只发生在那边。
  // 主线程只拿页元数据、位图和查询结果。
  const engine = createEngine(options.engine);
  // 每次 render 自增：晚到的位图不能盖掉新页。
  let renderToken = 0;
  // 位图按页缓存成 canvas，翻页动画与预取共用。
  // （缓存在 clearPageCache 里随章节/尺寸失效。）

  function hasClass(name) {
    const list = document.body && document.body.classList;
    return Boolean(list && typeof list.contains === "function" && list.contains(name));
  }

  function setStatus(text) {
    statusEl.textContent = text;
    onStatus(text);
  }

  // 阅读区始终铺满整个 reader-view。顶栏/底栏只是覆盖层，显隐不改变
  // 排版尺寸；正文用上/下不对称的页边距避开工具栏，所以切换工具栏
  // 不会重排、不会跳页。旧实现把 chrome 放回 flex 流里，一显隐就改
  // 约束，必须 relayout——这里彻底去掉那条路径。
  function viewSize() {
    const stage = stageEl || mainEl;
    const width = stage && stage.clientWidth ? stage.clientWidth : window.innerWidth || 1200;
    const height = stage && stage.clientHeight ? stage.clientHeight : window.innerHeight || 900;
    return {
      width: Math.max(280, Math.round(width)),
      height: Math.max(320, Math.round(height)),
    };
  }

  function chromeInsets() {
    const top = element("reader-top");
    const bottom = element("reader-bottom");
    return {
      top: (top && top.offsetHeight) || 54,
      bottom: (bottom && bottom.offsetHeight) || 62,
    };
  }

  function layoutDims() {
    const side = clamp(settings.margin, 20, 120);
    const chrome = chromeInsets();
    const view = viewSize();
    return {
      width: view.width,
      height: view.height,
      left: side,
      right: side,
      // 工具栏覆盖在页面上，正文至少要让开它的高度；四边因此不对称。
      top: Math.max(side, chrome.top + 8),
      bottom: Math.max(side, chrome.bottom + 8),
    };
  }

  function layoutFontScale() {
    const base = baseFontSize > 0 ? baseFontSize : DEFAULT_SETTINGS.fontSize;
    return clamp(settings.fontSize / base, 0.5, 3.0);
  }

  function sameDims(a, b) {
    return Boolean(
      a &&
        b &&
        Math.abs(a.width - b.width) < 0.5 &&
        Math.abs(a.height - b.height) < 0.5 &&
        Math.abs(a.left - b.left) < 0.5 &&
        Math.abs(a.right - b.right) < 0.5 &&
        Math.abs(a.top - b.top) < 0.5 &&
        Math.abs(a.bottom - b.bottom) < 0.5,
    );
  }

  // 设备像素比：3 是分页位图的上限，再高只会吃内存。
  function pageDpr() {
    return Math.min(window.devicePixelRatio || 1, 3);
  }

  // 把一章的某一页画到离屏 canvas：坐标和字体全部来自 layout IR，
  // 字形由 Canvas2D 用浏览器自带字体直接绘制（不做 Rust 光栅）。
  function renderPageCanvas(index) {
    if (!layout || !layout.ir || !layout.pages[index]) {
      return null;
    }
    const info = layout.pages[index];
    const dpr = renderDpr || pageDpr();
    const w = (info.size.w || PAGE_W) + info.inset.left + info.inset.right;
    const h = (info.size.h || PAGE_H) + info.inset.top + info.inset.bottom;
    const snap = document.createElement("canvas");
    snap.width = Math.max(1, Math.round(w * dpr));
    snap.height = Math.max(1, Math.round(h * dpr));
    const snapCtx = snap.getContext("2d");
    if (!snapCtx || typeof snapCtx.fillText !== "function") {
      return null;
    }
    snapCtx.setTransform(dpr, 0, 0, dpr, 0, 0);
    drawPage(snapCtx, layout, index, {
      width: w,
      height: h,
      bold: Boolean(settings.bold),
      images: layout.images,
    });
    return snap;
  }

  // 主题滤镜写在 `#page` 上（sepia/dark），引擎只认纸色与墨色。
  // 动画快照是独立 canvas，必须自己带上同一个滤镜，否则滑动时会闪色。
  function pageFilter() {
    try {
      const style = window.getComputedStyle ? window.getComputedStyle(canvas) : null;
      return (style && style.filter) || "";
    } catch (error) {
      return "";
    }
  }

  async function render() {
    if (settings.mode === "scroll") {
      return renderView();
    }
    if (!layout || !layout.pages.length) {
      return;
    }
    const shown = clamp(page, 0, layout.pages.length - 1);
    page = shown;
    const info = layout.pages[shown];
    const dpr = pageDpr();
    const w = (info.size.w || PAGE_W) + info.inset.left + info.inset.right;
    const h = (info.size.h || PAGE_H) + info.inset.top + info.inset.bottom;
    const pixelW = Math.round(w * dpr);
    const pixelH = Math.round(h * dpr);
    // 尺寸没变就不要重设 width/height：那会重新分配整个后备缓冲。
    if (canvas.width !== pixelW || canvas.height !== pixelH) {
      canvas.width = pixelW;
      canvas.height = pixelH;
    }
    canvas.style.width = `${w}px`;
    canvas.style.height = `${h}px`;
    if (renderDpr !== dpr) {
      clearPageCache();
    }
    renderDpr = dpr;
    const token = ++renderToken;
    const cached = canCopy ? cachedPageCanvas(shown) : null;
    if (cached && cached.width === pixelW && cached.height === pixelH) {
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.drawImage(cached, 0, 0);
    } else {
      const snap = renderPageCanvas(shown);
      if (token !== renderToken || page !== shown) {
        return;
      }
      if (snap) {
        cachePageCanvas(shown, snap);
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.drawImage(snap, 0, 0);
      }
    }
    syncSelectionLayer(w, h, dpr);
    paintSelection();
    if (labelEl) {
      labelEl.textContent = `第 ${chapter + 1} 章 · ${shown + 1}/${layout.pages.length}`;
    }
    if (titleEl && book.title) {
      document.title = `${book.title} · ${shown + 1}`;
    }
    const percent = bookProgress(shown);
    if (progressEl) {
      progressEl.textContent = `${(percent * 100).toFixed(1)}%`;
    }
    if (seekEl) {
      seekEl.value = String(Math.round(percent * 1000));
    }
    prevEl.disabled = shown === 0 && chapter === 0;
    nextEl.disabled = shown === layout.pages.length - 1 && chapter === book.spine.length - 1;
    schedulePrefetch();
  }

  function pageCanvasKey(index) {
    return `${layoutToken}:${index}:${renderDpr}`;
  }

  function clearPageCache() {
    pageSnapshots.clear();
    if (prefetchTimer) {
      clearTimeout(prefetchTimer);
      prefetchTimer = 0;
    }
  }

  function cachedPageCanvas(index) {
    return pageSnapshots.get(pageCanvasKey(index)) || null;
  }

  function cachePageCanvas(index, snap) {
    if (!snap) {
      return;
    }
    pageSnapshots.set(pageCanvasKey(index), snap);
    while (pageSnapshots.size > 4) {
      const oldest = pageSnapshots.keys().next().value;
      pageSnapshots.delete(oldest);
    }
  }


  // 快照缓存缺失时现取一张（引擎一次调用，主线程不做光栅）。
  async function ensurePageCanvas(index) {
    const cached = cachedPageCanvas(index);
    if (cached) {
      return cached;
    }
    const snap = await renderPageCanvas(index);
    if (snap) {
      cachePageCanvas(index, snap);
    }
    return snap;
  }

  function schedulePrefetch() {
    if (!canCopy || settings.mode === "scroll" || !layout || animating || turn) {
      return;
    }
    if (prefetchTimer) {
      clearTimeout(prefetchTimer);
    }
    prefetchTimer = setTimeout(() => {
      prefetchTimer = 0;
      prefetchNeighbor();
    }, 120);
  }

  async function prefetchNeighbor() {
    if (!canCopy || !layout || animating || turn) {
      return;
    }
    const token = layoutToken;
    const index = [page + 1, page - 1].find(
      (candidate) =>
        candidate >= 0 &&
        candidate < layout.pages.length &&
        !cachedPageCanvas(candidate),
    );
    if (index === undefined) {
      return;
    }
    const run = async () => {
      if (token !== layoutToken || !layout || animating || turn) {
        return;
      }
      cachePageCanvas(index, renderPageCanvas(index));
      // 一次只预渲染一页：首屏交互优先，另一页留给下一次空闲。
      if (
        [page + 1, page - 1].some(
          (candidate) =>
            candidate >= 0 &&
            candidate < layout.pages.length &&
            !cachedPageCanvas(candidate),
        )
      ) {
        prefetchTimer = setTimeout(() => {
          prefetchTimer = 0;
          prefetchNeighbor();
        }, 90);
      }
    };
    if (typeof requestIdleCallback === "function") {
      requestIdleCallback(run, { timeout: 800 });
    } else {
      setTimeout(run, 40);
    }
  }

  function syncSelectionLayer(width, height, dpr) {
    if (!selectionCanvas) {
      return;
    }
    const pixelW = Math.round(width * dpr);
    const pixelH = Math.round(height * dpr);
    if (selectionCanvas.width !== pixelW || selectionCanvas.height !== pixelH) {
      selectionCanvas.width = pixelW;
      selectionCanvas.height = pixelH;
    }
    selectionCanvas.style.width = `${width}px`;
    selectionCanvas.style.height = `${height}px`;
    selectionCanvas.style.left = `${canvas.offsetLeft || 0}px`;
    selectionCanvas.style.top = `${canvas.offsetTop || 0}px`;
    if (selectionCtx && typeof selectionCtx.setTransform === "function") {
      selectionCtx.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
  }

  // 选区画在独立透明层上；拖动选区只清这一层，正文页不重绘。
  function paintSelection() {
    if (!selectionCanvas || !selectionCtx) {
      return;
    }
    if (typeof selectionCtx.clearRect === "function") {
      selectionCtx.save();
      selectionCtx.setTransform(1, 0, 0, 1, 0, 0);
      selectionCtx.clearRect(0, 0, selectionCanvas.width, selectionCanvas.height);
      selectionCtx.restore();
    }
    selection.draw(selectionCtx);
  }

  function bookProgress(shown) {
    if (settings.mode === "scroll") {
      return clamp(viewPercent, 0, 1);
    }
    const info = layout.pages[shown];
    const inChapter = Number(info.progress) || 0;
    const total = book && book.spine.length ? book.spine.length : 1;
    return clamp((chapter + inChapter) / total, 0, 1);
  }

  function saveProgressSoon() {
    if (progressTimer) {
      clearTimeout(progressTimer);
    }
    progressTimer = setTimeout(saveProgress, 350);
  }

  function saveProgress() {
    if (progressTimer) {
      clearTimeout(progressTimer);
      progressTimer = 0;
    }
    if (!currentRecord || !book) {
      return;
    }
    const info = layout && layout.pages[page];
    const record = {
      spine: pos.spine,
      y: pos.y,
      line: settings.mode === "paged" && info ? info.lines.start : undefined,
      page: settings.mode === "paged" ? page : 0,
      percent: bookProgress(page),
      updated: Date.now(),
    };
    Promise.resolve(store.putProgress(currentRecord.id, record)).catch(() => {});
  }

  function highlightToc() {
    for (const item of tocItems) {
      const active = item.entry.spine === chapter;
      item.button.className = active ? "toc-entry active" : "toc-entry";
    }
  }

  async function fillToc() {
    let entries = [];
    try {
      entries = await engine.toc();
    } catch (error) {
      entries = [];
    }
    tocEl.replaceChildren();
    tocItems = [];
    if (!entries.length) {
      return;
    }
    const root = document.createElement("ul");
    const levels = [{ depth: 0, list: root, lastLi: null }];
    for (const entry of entries) {
      while (levels.length > 1 && entry.depth < levels[levels.length - 1].depth) {
        levels.pop();
      }
      let level = levels[levels.length - 1];
      if (entry.depth > level.depth) {
        const sub = document.createElement("ul");
        if (level.lastLi) {
          level.lastLi.append(sub);
        } else {
          level.list.append(sub);
        }
        level = { depth: entry.depth, list: sub, lastLi: null };
        levels.push(level);
      }
      const li = document.createElement("li");
      const button = document.createElement("button");
      button.type = "button";
      button.className = "toc-entry";
      button.textContent = entry.label;
      if (entry.spine === null) {
        button.disabled = true;
      } else {
        button.addEventListener("click", () => {
          goToToc(entry);
        });
      }
      li.append(button);
      level.list.append(li);
      level.lastLi = li;
      tocItems.push({ entry, button });
    }
    tocEl.append(root);
    highlightToc();
  }

  async function updateBook() {
    titleEl.textContent = book.title || currentRecord?.title || "untitled";
    metaEl.textContent = currentRecord?.author || book.creator || book.language || book.lang || "";
    await fillToc();
  }

  async function goToToc(entry) {
    if (entry.spine === null) {
      return;
    }
    try {
      await layoutChapter(entry.spine, settings.mode === "scroll" ? { y: 0 } : 0);
      if (entry.fragment) {
        await jumpToFragment(entry.fragment);
      }
      closePanelsAndRead();
    } catch (error) {
      setStatus(String(error.message || error));
    }
  }

  function closePanels() {
    if (document.body) {
      document.body.classList.remove("toc-open", "settings-open", "search-open");
    }
  }

  function isNarrowView() {
    return (window.innerWidth || 1200) < 700;
  }

  function clearChromeTimer() {
    if (chromeTimer) {
      clearTimeout(chromeTimer);
      chromeTimer = 0;
    }
  }

  function hideHint() {
    if (hintTimer) {
      clearTimeout(hintTimer);
      hintTimer = 0;
    }
    if (hintEl) {
      hintEl.hidden = true;
    }
  }

  function showHint(text, delay = 2600) {
    if (!hintEl) {
      return;
    }
    hintEl.textContent = text;
    hintEl.hidden = false;
    clearTimeout(hintTimer);
    hintTimer = setTimeout(() => {
      hintTimer = 0;
      hintEl.hidden = true;
    }, delay);
  }

  function scheduleChromeHide(delay = 2800) {
    clearChromeTimer();
    if (!book || !isNarrowView()) {
      return;
    }
    chromeTimer = setTimeout(() => {
      chromeTimer = 0;
      if (
        hasClass("chrome-hidden") ||
        hasClass("toc-open") ||
        hasClass("settings-open") ||
        hasClass("search-open")
      ) {
        return;
      }
      setChromeHidden(true);
    }, delay);
  }

  function setChromeHidden(hidden) {
    if (!document.body) {
      return;
    }
    clearChromeTimer();
    document.body.classList.toggle("chrome-hidden", Boolean(hidden));
    if (hidden) {
      closePanels();
    }
    // 不 relayout：chrome 是覆盖层，页面几何完全不变。
  }

  function toggleChrome() {
    hideHint();
    if (hasClass("chrome-hidden")) {
      setChromeHidden(false);
      scheduleChromeHide(3200);
    } else {
      setChromeHidden(true);
    }
  }

  function closePanelsAndRead() {
    closePanels();
    if (book && isNarrowView()) {
      setChromeHidden(true);
    }
  }

  // ---- 全文搜索 -----------------------------------------------------------

  function searchQuery() {
    return searchInputEl ? String(searchInputEl.value || "").trim() : "";
  }

  function setSearchOpen(open) {
    if (!document.body) {
      return;
    }
    document.body.classList.toggle("search-open", Boolean(open));
    if (open) {
      document.body.classList.remove("toc-open", "settings-open");
      if (searchInputEl) {
        searchInputEl.focus();
      }
      if (!searchQuery() && searchSummaryEl) {
        searchSummaryEl.textContent = "输入关键词，搜索整本书";
      }
    }
  }

  function scheduleSearch() {
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = 0;
    }
    const query = searchQuery();
    if (!query) {
      searchToken += 1;
      renderSearchResults("", null);
      return;
    }
    searchTimer = setTimeout(() => {
      searchTimer = 0;
      runSearch(query).catch((error) => setStatus(String(error.message || error)));
    }, 220);
  }

  async function runSearch(query) {
    const token = ++searchToken;
    if (searchSummaryEl) {
      searchSummaryEl.textContent = "正在搜索…";
    }
    const result = await engine.search(query, 80);
    if (token !== searchToken) {
      return;
    }
    renderSearchResults(query, result);
  }

  function searchResultPart(before, text, after, ellipsisBefore, ellipsisAfter) {
    const line = document.createElement("span");
    if (ellipsisBefore) {
      line.append("…");
    }
    if (before) {
      line.append(before);
    }
    const mark = document.createElement("mark");
    mark.textContent = text;
    line.append(mark);
    if (after) {
      line.append(after);
    }
    if (ellipsisAfter) {
      line.append("…");
    }
    return line;
  }

  function renderSearchResults(query, result) {
    if (!searchResultsEl) {
      return;
    }
    searchResultsEl.replaceChildren();
    const hits = (result && result.hits) || [];
    if (!query) {
      if (searchSummaryEl) {
        searchSummaryEl.textContent = "输入关键词，搜索整本书";
      }
      return;
    }
    if (!hits.length) {
      const empty = document.createElement("p");
      empty.className = "search-empty";
      empty.textContent = result && result.skipped ? "没有找到匹配；有章节解析失败。" : "没有找到匹配。";
      searchResultsEl.append(empty);
      if (searchSummaryEl) {
        searchSummaryEl.textContent = "0 条结果";
      }
      return;
    }
    for (const hit of hits) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "search-result";
      if (typeof button.setAttribute === "function") {
        button.setAttribute("role", "listitem");
      }
      const title = document.createElement("strong");
      title.textContent = hit.chapter || `第 ${hit.spine + 1} 章`;
      button.append(title);
      button.append(
        searchResultPart(
          hit.before,
          hit.text,
          hit.after,
          hit.ellipsisBefore,
          hit.ellipsisAfter,
        ),
      );
      button.addEventListener("click", () => {
        goToSearchHit(hit).catch((error) => setStatus(String(error.message || error)));
      });
      searchResultsEl.append(button);
    }
    if (searchSummaryEl) {
      let text = `${hits.length} 条结果`;
      if (result && result.truncated) {
        text += "（只显示前 80 条）";
      }
      if (result && result.skipped) {
        text += ` · ${result.skipped} 章无法解析`;
      }
      searchSummaryEl.textContent = text;
    }
  }

  async function goToSearchHit(hit) {
    if (!book || !hit) {
      return;
    }
    await layoutChapter(hit.spine, 0);
    const line = await engine.searchLocate(hit.spine, hit.node, hit.offset);
    if (line === null || line === undefined) {
      setStatus("命中位置不在这一章");
      return;
    }
    await jumpToLine(line);
    closePanelsAndRead();
  }

  // ---- 章节 / 页码 ---------------------------------------------------------

  function pageAt(y) {
    const pages = layout ? layout.pages : [];
    if (!pages.length) {
      return 0;
    }
    let found = 0;
    for (let index = 0; index < pages.length; index += 1) {
      if (pages[index].start <= y + 0.5) {
        found = index;
      } else {
        break;
      }
    }
    return found;
  }

  function pageStart(index) {
    const pages = layout ? layout.pages : [];
    if (!pages.length) {
      return 0;
    }
    return pages[clamp(index, 0, pages.length - 1)].start || 0;
  }

  // 章节入口是唯一的：先排同一份流，再由 `pos` 决定落在哪一页/哪一屏。
  async function layoutChapter(index, target) {
    if (animating || turn) {
      cancelAnimation();
    }
    clearPageCache();
    selection.clear();
    chapter = clamp(index, 0, book.spine.length - 1);
    const dims = layoutDims();
    const top = settings.mode === "scroll" ? 0 : dims.top;
    const bottom = settings.mode === "scroll" ? 0 : dims.bottom;
    const viewport = { ...dims, top, bottom };
    layoutDimsUsed = dims;
    const token = ++layoutToken;
    let result;
    try {
      await ensureView(viewport);
      result = await engine.layout({
        spine: chapter,
        width: dims.width,
        height: dims.height,
        left: dims.left,
        right: dims.right,
        top,
        bottom,
        fontScale: layoutFontScale(),
        lineScale: settings.lineHeight,
        letter: settings.letterSpacing,
        align: ALIGN_CODES[settings.align] ?? 0,
      });
    } catch (error) {
      throw new Error(`第 ${chapter + 1} 章排版失败：${error.message || error}`);
    }
    if (token !== layoutToken) {
      return;
    }
    const contentHeight =
      Number(result && result.ir ? result.ir.content_height : 0) ||
      Number(await engine.contentHeight().catch(() => 0)) ||
      0;
    const images = await loadIrImages(chapter, result.ir);
    if (token !== layoutToken) {
      return;
    }
    layout = {
      pages: pagesFromMeta(result.pages),
      contentHeight,
      ir: result.ir,
      fonts: result.fonts || [],
      images,
    };
    let y = 0;
    if (target === "last") {
      y = Math.max(0, contentHeight - dims.height);
    } else if (target && typeof target === "object") {
      if (Number.isInteger(target.line)) {
        const found = await engine.viewLine(chapter, target.line).catch(() => null);
        if (found && found.spine !== 0xffffffff) {
          y = found.y;
        }
      } else if (Number.isFinite(target.y)) {
        y = target.y;
      } else if (Number.isFinite(target.ratio)) {
        y = clamp(target.ratio, 0, 1) * contentHeight;
      } else if (Number.isInteger(target.page)) {
        y = pageStart(target.page);
      }
    } else if (Number.isInteger(target)) {
      y = pageStart(target);
    }
    let next = await engine.viewNormalize(chapter, y).catch(() => null);
    if (!next || next.spine === 0xffffffff) {
      next = { spine: chapter, y };
    }
    const movedChapter = chapter !== next.spine;
    pos = { spine: next.spine, y: next.y };
    chapter = pos.spine;
    if (movedChapter) {
      invalidateViewTile();
    }
    if (settings.mode === "scroll") {
      page = 0;
      await renderView();
    } else {
      page = pageAt(pos.y);
      pos.y = pageStart(page);
      await render();
    }
    highlightToc();
    saveProgressSoon();
  }

  // ---- 连续流 -------------------------------------------------------------

  // 宿主只负责“什么时候要下一块”；每块的高度由视口决定，引擎负责块内
  // 的测章、跨章拼接、图片解码和取消。滚动时只要相邻两块都在，就只
  // drawImage，不进入引擎。
  const FLOW_TILE_KEEP = 8;
  const FLOW_TILE_FRACTION = 0.5;
  const FLOW_TILE_PIXELS = 12_000_000;

  function viewKey(dims) {
    return [
      dims.width,
      dims.height,
      dims.left,
      dims.right,
      dims.top,
      dims.bottom,
      layoutFontScale(),
      settings.lineHeight,
      settings.letterSpacing,
      ALIGN_CODES[settings.align] ?? 0,
    ].join("|");
  }

  function viewTileKey(spine, y, dpr, dims) {
    return `${spine}:${Math.round(y * 1000)}:${dpr}:${viewKey(dims)}`;
  }

  function viewTileHeight(dims, dpr) {
    const wanted = Math.max(1, Math.floor(dims.height * FLOW_TILE_FRACTION));
    const pixels = Math.max(
      1,
      Math.round(dims.width * dpr) * Math.round(wanted * dpr),
    );
    if (pixels <= FLOW_TILE_PIXELS) {
      return wanted;
    }
    // 极端 DPR/窗口下继续变矮；相邻块仍然按整数倍排布。
    return Math.max(1, Math.floor((wanted * FLOW_TILE_PIXELS) / pixels));
  }

  function viewTileRange(dims, dpr) {
    const height = viewTileHeight(dims, dpr);
    const viewport = Math.max(1, dims.height);
    const first = Math.floor(pos.y / height + 1e-6);
    const last = Math.floor((pos.y + viewport - 1e-4) / height);
    return { height, first, last };
  }

  function invalidateViewTile() {
    viewToken += 1;
    viewIrs.clear();
    viewTiles.clear();
    viewTilePending.clear();
    viewPrefetchPending.clear();
    viewPrefetchDone.clear();
    viewChapterHeight = 0;
  }

  async function ensureView(dims) {
    const viewport = settings.mode === "scroll" ? { ...dims, top: 0, bottom: 0 } : dims;
    const key = viewKey(viewport);
    if (viewSession && viewDims && viewSession.key === key) {
      return;
    }
    const count = await engine.viewBegin({
      width: viewport.width,
      height: viewport.height,
      left: viewport.left,
      right: viewport.right,
      top: viewport.top,
      bottom: viewport.bottom,
      fontScale: layoutFontScale(),
      lineScale: settings.lineHeight,
      letter: settings.letterSpacing,
      align: ALIGN_CODES[settings.align] ?? 0,
    });
    if (count < 0) {
      throw new Error("连续流初始化失败");
    }
    const total = await engine.viewTotalEstimate().catch(() => 0);
    invalidateViewTile();
    viewDims = viewport;
    viewSession = { key, count, total };
  }

  function sizeFlowCanvas(dims, dpr) {
    const pixelW = Math.round(dims.width * dpr);
    const pixelH = Math.round(dims.height * dpr);
    if (canvas.width !== pixelW || canvas.height !== pixelH) {
      canvas.width = pixelW;
      canvas.height = pixelH;
    }
    canvas.style.width = `${dims.width}px`;
    canvas.style.height = `${dims.height}px`;
  }

  function viewTileAt(spine, y, dims, dpr) {
    return viewTiles.get(viewTileKey(spine, y, dpr, dims)) || null;
  }

  function viewTileCovers(dims, dpr) {
    const range = viewTileRange(dims, dpr);
    if (range.last < range.first) {
      return false;
    }
    for (let index = range.first; index <= range.last; index += 1) {
      if (!viewTileAt(pos.spine, index * range.height, dims, dpr)) {
        return false;
      }
    }
    return true;
  }

  function drawViewTiles(dims, dpr) {
    const range = viewTileRange(dims, dpr);
    const width = Math.round(dims.width * dpr);
    let drew = false;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    for (let index = range.first; index <= range.last; index += 1) {
      const tile = viewTileAt(pos.spine, index * range.height, dims, dpr);
      if (!tile) {
        continue;
      }
      const top = Math.round((index * range.height - pos.y) * dpr);
      // 源和目标同尺寸；不缩放，字形像素相位不会因为块边界改变。
      ctx.drawImage(
        tile.canvas,
        0,
        0,
        tile.canvas.width,
        tile.canvas.height,
        0,
        top,
        width,
        tile.canvas.height,
      );
      drew = true;
    }
    return drew && viewTileCovers(dims, dpr);
  }

  function updateViewReadout(dims, dpr) {
    const range = viewTileRange(dims, dpr);
    const tile = viewTileAt(pos.spine, range.first * range.height, dims, dpr);
    if (tile && viewSession && viewSession.total > 0) {
      viewPercent = clamp(
        tile.progress + (pos.y - tile.y) / viewSession.total,
        0,
        1,
      );
    }
    const last = book ? book.spine.length - 1 : 0;
    if (labelEl) {
      labelEl.textContent = `第 ${chapter + 1} 章 · 连续流`;
    }
    if (titleEl && book && book.title) {
      document.title = `${book.title} · ${Math.round(viewPercent * 100)}%`;
    }
    if (progressEl) {
      progressEl.textContent = `${(viewPercent * 100).toFixed(1)}%`;
    }
    if (seekEl) {
      seekEl.value = String(Math.round(viewPercent * 1000));
    }
    prevEl.disabled = pos.spine === 0 && pos.y <= 0.5;
    nextEl.disabled =
      pos.spine === last &&
      viewChapterHeight > 0 &&
      pos.y >= viewChapterHeight - 0.5;
  }

  function sniffImageMime(bytes) {
    if (bytes.length >= 4 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) {
      return "image/png";
    }
    if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xd8) {
      return "image/jpeg";
    }
    if (bytes.length >= 4 && bytes[0] === 0x47 && bytes[1] === 0x49 && bytes[2] === 0x46) {
      return "image/gif";
    }
    return "application/octet-stream";
  }

  async function decodeImagePayload(payload) {
    if (!payload || payload.length < 5) {
      return null;
    }
    const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
    const mimeLen = view.getUint32(0, true);
    if (payload.length < 4 + mimeLen) {
      return null;
    }
    const label = new TextDecoder().decode(payload.subarray(4, 4 + mimeLen));
    const bytes = payload.subarray(4 + mimeLen);
    if (!bytes.length) {
      return null;
    }
    const blob = new Blob([bytes], { type: label || sniffImageMime(bytes) });
    if (typeof createImageBitmap === "function") {
      try {
        return await createImageBitmap(blob);
      } catch (error) {
        // SVG 等无法 createImageBitmap 的格式退回到 <img>。
      }
    }
    if (typeof Image !== "function") {
      return null;
    }
    const url = URL.createObjectURL(blob);
    try {
      return await new Promise((resolve) => {
        const image = new Image();
        image.onload = () => resolve(image);
        image.onerror = () => resolve(null);
        image.src = url;
      });
    } finally {
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    }
  }

  async function loadIrImages(spine, ir) {
    const map = new Map();
    const ids = collectImageIds(ir);
    if (!ids.length) {
      return map;
    }
    const images = await Promise.all(
      ids.map((id) =>
        engine
          .viewImage(spine, id)
          .then(decodeImagePayload)
          .catch(() => null),
      ),
    );
    for (let index = 0; index < ids.length; index += 1) {
      if (images[index]) {
        map.set(ids[index], images[index]);
      }
    }
    return map;
  }

  async function viewLayoutFor(spine, dims, token) {
    const key = `${viewKey(dims)}:${spine}`;
    const cached = viewIrs.get(key);
    if (cached) {
      return cached;
    }
    const payload = await engine.viewIR(spine);
    if (!payload || !payload.ir || token !== viewToken) {
      return null;
    }
    const images = await loadIrImages(spine, payload.ir);
    if (token !== viewToken) {
      return null;
    }
    const entry = {
      spine,
      ir: payload.ir,
      fonts: payload.fonts || [],
      images,
    };
    viewIrs.set(key, entry);
    return entry;
  }

  async function requestViewTile(spine, y, height, dims, dpr) {
    if (!viewSession || !book) {
      return;
    }
    const key = viewTileKey(spine, y, dpr, dims);
    if (viewTiles.has(key) || viewTilePending.has(key)) {
      return;
    }
    const token = viewToken;
    viewTilePending.add(key);
    try {
      const entry = await viewLayoutFor(spine, dims, token);
      if (!entry || token !== viewToken) {
        return;
      }
      const snap = document.createElement("canvas");
      snap.width = Math.max(1, Math.round(dims.width * dpr));
      snap.height = Math.max(1, Math.round(height * dpr));
      const snapCtx = snap.getContext("2d");
      if (!snapCtx || typeof snapCtx.fillText !== "function") {
        return;
      }
      snapCtx.setTransform(dpr, 0, 0, dpr, 0, 0);
      drawFlowWindow(snapCtx, entry, y, height, {
        width: dims.width,
        height,
        bold: Boolean(settings.bold),
        images: entry.images,
      });
      const info = await engine.viewChapter(spine).catch(() => null);
      const progress = await engine.viewProgress(spine, y).catch(() => 0);
      if (token !== viewToken) {
        return;
      }
      if (spine === pos.spine) {
        viewChapterHeight = info ? Number(info.height) || 0 : viewChapterHeight;
      }
      viewTiles.set(key, {
        spine,
        y,
        height,
        dpr,
        canvas: snap,
        progress: clamp(Number(progress) || 0, 0, 1),
      });
      if (viewTiles.size > FLOW_TILE_KEEP) {
        for (const stale of viewTiles.keys()) {
          if (viewTiles.size <= FLOW_TILE_KEEP) {
            break;
          }
          if (stale !== key && !stale.startsWith(`${pos.spine}:`)) {
            viewTiles.delete(stale);
          }
        }
      }
      drawViewTiles(dims, dpr);
      updateViewReadout(dims, dpr);
      ensureViewTiles(dims, dpr);
    } finally {
      viewTilePending.delete(key);
    }
  }

  function requestViewPrefetch(spine, y, height, dims, dpr) {
    if (!viewSession || !book) {
      return;
    }
    const key = viewTileKey(spine, y, dpr, dims);
    if (viewPrefetchDone.has(key) || viewPrefetchPending.has(key)) {
      return;
    }
    // 下一屏的 IR 取回来以后，瓦片本身在主线程画；这里只做排版预热。
    const token = viewToken;
    viewPrefetchPending.add(key);
    viewLayoutFor(spine, dims, token)
      .then(() => {
        if (token === viewToken) {
          viewPrefetchDone.add(key);
        }
      })
      .catch(() => {})
      .finally(() => {
        viewPrefetchPending.delete(key);
      });
  }

  // 下一章的首屏也提前量出来：章节首次排版往往比画一屏贵一个数量级。
  function prefetchNextChapter(dims, dpr) {
    if (!viewSession || !book || viewChapterHeight <= 0) {
      return;
    }
    const next = pos.spine + 1;
    if (next >= book.spine.length) {
      return;
    }
    if (pos.y + dims.height * 2 < viewChapterHeight) {
      return;
    }
    requestViewPrefetch(next, 0, dims.height, dims, dpr);
  }

  // 需要当前块和下一块；离块尾足够近时再要第三块，避免在边界上等。
  function ensureViewTiles(dims, dpr) {
    if (!viewSession || !book) {
      return;
    }
    const range = viewTileRange(dims, dpr);
    for (let index = range.first; index <= range.last; index += 1) {
      const y = index * range.height;
      if (!viewTileAt(pos.spine, y, dims, dpr)) {
        requestViewTile(pos.spine, y, range.height, dims, dpr).catch(() => {});
      }
    }
    // 往后多备两块：视线到边界时，下一块已经在队列里或已经画好。
    for (let index = range.last + 1; index <= range.last + 2; index += 1) {
      const y = index * range.height;
      if (!viewTileAt(pos.spine, y, dims, dpr)) {
        requestViewPrefetch(pos.spine, y, range.height, dims, dpr);
        requestViewTile(pos.spine, y, range.height, dims, dpr).catch(
          () => {},
        );
      }
    }
    prefetchNextChapter(dims, dpr);
  }

  async function renderView() {
    drawViewNow();
  }

  function drawViewNow() {
    if (!viewSession || !book) {
      return;
    }
    const dims = layoutDims();
    const dpr = pageDpr();
    sizeFlowCanvas(dims, dpr);
    if (renderDpr !== dpr) {
      invalidateViewTile();
    }
    renderDpr = dpr;
    drawViewTiles(dims, dpr);
    updateViewReadout(dims, dpr);
    syncSelectionLayer(dims.width, dims.height, dpr);
    paintSelection();
    ensureViewTiles(dims, dpr);
  }

  // 滚轮/触摸会连续触发；先累计，再按顺序一次画一屏，避免把事件丢掉。
  let viewPending = 0;
  let viewDraining = false;

  function nudgeView(dy) {
    if (!Number.isFinite(dy) || dy === 0) {
      return;
    }
    viewPending += dy;
    if (!viewDraining) {
      drainView();
    }
  }

  async function drainView() {
    viewDraining = true;
    try {
      while (viewPending !== 0) {
        const dy = viewPending;
        viewPending = 0;
        await viewScrollBy(dy);
      }
    } finally {
      viewDraining = false;
    }
  }

  async function viewScrollBy(dy) {
    if (!book || busy || turning || !Number.isFinite(dy) || dy === 0) {
      return;
    }
    turning = true;
    try {
      const dims = layoutDims();
      await ensureView(dims);
      const next = await engine.viewAdvance(pos.spine, pos.y, dy);
      if (!next || next.spine === 0xffffffff) {
        return;
      }
      const movedChapter = pos.spine !== next.spine;
      pos = { spine: next.spine, y: next.y };
      chapter = pos.spine;
      if (movedChapter) {
        viewChapterHeight = 0;
      }
      highlightToc();
      drawViewNow();
      saveProgressSoon();
    } catch (error) {
      setStatus(String(error.message || error));
    } finally {
      turning = false;
    }
  }

  // 引擎只送页盒子/行区间/进度，整份 IR 不再过线程。
  function pagesFromMeta(meta) {
    const pages = [];
    const values = (meta && meta.values) || [];
    const count = (meta && meta.count) || 0;
    for (let index = 0; index < count; index += 1) {
      const at = index * PAGE_META_STRIDE;
      pages.push({
        index,
        start: values[at],
        size: { w: values[at + 1], h: values[at + 2] },
        inset: {
          left: values[at + 3],
          right: values[at + 4],
          top: values[at + 5],
          bottom: values[at + 6],
        },
        lines: { start: values[at + 7] | 0, len: values[at + 8] | 0 },
        progress: values[at + 9],
      });
    }
    return pages;
  }

  async function relayout(position) {
    if (!book) {
      return;
    }
    if (!layout) {
      await layoutChapter(pos.spine, 0);
      return;
    }
    const keep = position
      || (settings.mode === "scroll"
        ? { y: pos.y }
        : { line: layout.pages[page]?.lines.start ?? 0 });
    await layoutChapter(pos.spine, keep);
  }

  // ---- 翻页动画 -----------------------------------------------------------

  function snapshotPage() {
    if (!canvas.width || !canvas.height) {
      return null;
    }
    try {
      const snap = document.createElement("canvas");
      snap.width = canvas.width;
      snap.height = canvas.height;
      const snapCtx = snap.getContext("2d");
      if (!snapCtx || typeof snapCtx.drawImage !== "function") {
        return null;
      }
      snapCtx.drawImage(canvas, 0, 0);
      return snap;
    } catch (error) {
      return null;
    }
  }

  function pageCssWidth() {
    const width = parseFloat(canvas.style.width);
    return width > 0 ? width : canvas.clientWidth || canvas.width || 1;
  }

  // 把快照铺在 #page 上面；canvas 本身留在下面，动画结束再显示。
  function placeOverlay(snap) {
    const stage = stageEl || canvas.parentNode;
    if (!stage || !snap) {
      return null;
    }
    const width = pageCssWidth();
    const height = parseFloat(canvas.style.height) || canvas.clientHeight || canvas.height;
    snap.style.position = "absolute";
    snap.style.left = `${canvas.offsetLeft || 0}px`;
    snap.style.top = `${canvas.offsetTop || 0}px`;
    snap.style.width = `${width}px`;
    snap.style.height = `${height}px`;
    snap.style.background = "#fff";
    const filter = pageFilter();
    if (filter && filter !== "none") {
      snap.style.filter = filter;
    }
    snap.style.pointerEvents = "none";
    snap.style.zIndex = "2";
    snap.style.willChange = "transform, opacity";
    if (canvas.style.borderRadius) {
      snap.style.borderRadius = canvas.style.borderRadius;
    }
    if (typeof stage.appendChild === "function") {
      stage.appendChild(snap);
    } else if (typeof stage.append === "function") {
      stage.append(snap);
    } else {
      return null;
    }
    animationEls.push(snap);
    return snap;
  }

  function dropOverlays() {
    for (const el of animationEls) {
      if (el && typeof el.remove === "function") {
        el.remove();
      } else if (el && el.parentNode && typeof el.parentNode.removeChild === "function") {
        el.parentNode.removeChild(el);
      }
    }
    animationEls = [];
  }

  function resetCanvasStyle() {
    canvas.style.transform = "";
    canvas.style.transition = "";
    canvas.style.visibility = "";
  }

  function nextFrame(fn) {
    if (typeof requestAnimationFrame === "function") {
      requestAnimationFrame(() => requestAnimationFrame(fn));
    } else {
      setTimeout(fn, 0);
    }
  }

  // 所有动画都走同一个 token：新动画/取消会让旧回调自动作废，避免快速翻页时
  // 旧计时器把新快照删掉。
  function beginAnimation(ms, after) {
    const token = ++animationToken;
    animating = true;
    if (animationTimer) {
      clearTimeout(animationTimer);
    }
    animationTimer = setTimeout(() => {
      animationTimer = 0;
      if (token !== animationToken) {
        return;
      }
      animating = false;
      dropOverlays();
      resetCanvasStyle();
      if (after) {
        after();
      }
    }, ms);
  }

  function cancelAnimation() {
    animationToken += 1;
    if (animationTimer) {
      clearTimeout(animationTimer);
      animationTimer = 0;
    }
    animating = false;
    turn = null;
    dropOverlays();
    resetCanvasStyle();
  }

  function playFade(snap) {
    const el = placeOverlay(snap);
    if (!el) {
      return;
    }
    el.style.opacity = "1";
    el.style.transition = `opacity ${FADE_MS}ms ease`;
    nextFrame(() => {
      el.style.opacity = "0";
    });
    beginAnimation(FADE_MS + 60);
  }

  function playSlide(snap, direction, targetSnap) {
    const toSnap = targetSnap || snapshotPage();
    if (!toSnap) {
      return;
    }
    const oldEl = placeOverlay(snap);
    const newEl = placeOverlay(toSnap);
    if (!oldEl || !newEl) {
      dropOverlays();
      return;
    }
    const width = pageCssWidth();
    canvas.style.visibility = "hidden";
    oldEl.style.transform = "translate3d(0,0,0)";
    newEl.style.transform = `translate3d(${direction * width}px,0,0)`;
    nextFrame(() => {
      oldEl.style.transition = `transform ${SLIDE_MS}ms ${SLIDE_EASE}`;
      newEl.style.transition = `transform ${SLIDE_MS}ms ${SLIDE_EASE}`;
      oldEl.style.transform = `translate3d(${-direction * width}px,0,0)`;
      newEl.style.transform = "translate3d(0,0,0)";
    });
    beginAnimation(SLIDE_MS + 60);
  }

  async function animatePageTo(target, direction) {
    const mode = settings.animation;
    const from = page;
    const snap = mode === "none" ? null : snapshotPage();
    if (snap) {
      cachePageCanvas(from, snap);
    }
    // 目标位图在切换前就位：动画第一帧不会出现“空页”。
    const targetSnap = mode === "none" ? null : await ensurePageCanvas(target);
    if (page !== from) {
      return;
    }
    selection.clear();
    page = target;
    pos = { spine: chapter, y: pageStart(target) };
    await render();
    saveProgressSoon();
    if (!snap || mode === "none") {
      return;
    }
    if (mode === "fade") {
      playFade(snap);
    } else {
      playSlide(snap, direction, targetSnap);
    }
  }

  async function animateChapterTo(index, direction) {
    const mode = settings.animation;
    const snap = mode === "none" ? null : snapshotPage();
    await layoutChapter(index, direction > 0 ? 0 : "last");
    if (!snap || mode === "none") {
      return;
    }
    if (mode === "fade") {
      playFade(snap);
    } else {
      playSlide(snap, direction);
    }
  }

  async function turnPage(direction) {
    if (!layout || busy || animating || turning) {
      return;
    }
    turning = true;
    try {
      if (direction > 0) {
        if (page + 1 < layout.pages.length) {
          await animatePageTo(page + 1, 1);
        } else if (chapter + 1 < book.spine.length) {
          await animateChapterTo(chapter + 1, 1);
        }
      } else if (page > 0) {
        await animatePageTo(page - 1, -1);
      } else if (chapter > 0) {
        await animateChapterTo(chapter - 1, -1);
      }
    } catch (error) {
      setStatus(String(error.message || error));
    } finally {
      turning = false;
    }
    if (!hasClass("chrome-hidden")) {
      scheduleChromeHide(1800);
    }
  }

  function nextPage() {
    if (settings.mode === "scroll") {
      nudgeView(viewSize().height * 0.88);
      return undefined;
    }
    return turnPage(1);
  }

  function prevPage() {
    if (settings.mode === "scroll") {
      nudgeView(-viewSize().height * 0.88);
      return undefined;
    }
    return turnPage(-1);
  }

  // 跟手滑动：先抓当前页，再把目标页临时画到 canvas 上抓第二张快照，
  // 随后恢复原页。两张快照跟手指移动，松手时按位移+速度决定翻页或回弹。
  async function beginSwipe(direction) {
    if (settings.mode === "scroll" || !layout || busy || animating || turning || settings.animation !== "slide") {
      return false;
    }
    const forward = direction === "next";
    const target = forward ? page + 1 : page - 1;
    if (target < 0 || target >= layout.pages.length) {
      return false;
    }
    const from = page;
    const fromSnap = snapshotPage();
    if (!fromSnap) {
      return false;
    }
    // 邻页通常已经预取好；没有就现取一张（异步，主线程只等一次 RPC），
    // 手指已经开始动时最多晚一帧跟上。
    const toSnap = await ensurePageCanvas(target);
    if (!toSnap || page !== from) {
      return false;
    }
    cachePageCanvas(from, fromSnap);
    const oldEl = placeOverlay(fromSnap);
    const newEl = placeOverlay(toSnap);
    if (!oldEl || !newEl) {
      cancelAnimation();
      return false;
    }
    canvas.style.visibility = "hidden";
    turn = {
      direction: forward ? 1 : -1,
      target,
      oldEl,
      newEl,
      width: pageCssWidth(),
      dx: 0,
    };
    animating = true;
    applySwipeDrag(0);
    return true;
  }

  function applySwipeDrag(dx) {
    if (!turn) {
      return;
    }
    const width = Math.max(1, turn.width);
    const distance = turn.direction > 0 ? clamp(dx, -width, 0) : clamp(dx, 0, width);
    turn.dx = distance;
    turn.oldEl.style.transform = `translate3d(${distance}px,0,0)`;
    turn.newEl.style.transform =
      `translate3d(${distance + turn.direction * width}px,0,0)`;
  }

  function endSwipe(dx, dt) {
    if (!turn) {
      return;
    }
    const active = turn;
    const width = Math.max(1, active.width);
    const velocity = dx / Math.max(1, dt);
    const projected = active.dx + velocity * 120;
    const commit = Math.abs(projected) > width * SWIPE_COMMIT_RATIO;
    const finalDx = commit ? -active.direction * width : 0;
    active.oldEl.style.transition = `transform ${SLIDE_MS}ms ${SLIDE_EASE}`;
    active.newEl.style.transition = `transform ${SLIDE_MS}ms ${SLIDE_EASE}`;
    nextFrame(() => {
      active.oldEl.style.transform = `translate3d(${finalDx}px,0,0)`;
      active.newEl.style.transform =
        `translate3d(${finalDx + active.direction * width}px,0,0)`;
    });
    beginAnimation(SLIDE_MS + 40, () => {
      turn = null;
      if (commit) {
        page = active.target;
        pos = { spine: chapter, y: pageStart(active.target) };
        selection.clear();
        render();
        saveProgressSoon();
      }
    });
    if (!hasClass("chrome-hidden")) {
      scheduleChromeHide(1800);
    }
  }

  function cancelSwipe() {
    cancelAnimation();
  }

  async function applyPosition(next) {
    if (!next || next.spine === 0xffffffff) {
      return false;
    }
    pos = { spine: next.spine, y: next.y };
    chapter = pos.spine;
    if (settings.mode === "scroll") {
      await renderView();
    } else {
      page = pageAt(pos.y);
      pos.y = pageStart(page);
      await render();
    }
    highlightToc();
    saveProgressSoon();
    return true;
  }

  async function seekTo(fraction) {
    if (!book) {
      return;
    }
    const dims = layoutDims();
    const top = settings.mode === "scroll" ? 0 : dims.top;
    const bottom = settings.mode === "scroll" ? 0 : dims.bottom;
    await ensureView({ ...dims, top, bottom });
    const next = await engine
      .viewPosAtOffset(clamp(fraction, 0, 1) * viewSession.total)
      .catch(() => null);
    if (next && next.spine !== 0xffffffff) {
      await layoutChapter(next.spine, { y: next.y });
    }
  }

  // ---- 链接 / 锚点 ---------------------------------------------------------

  function spineIndexOfPath(path) {
    const clean = (value) => value.replace(/^\.\//, "").toLowerCase();
    const want = clean(path);
    if (!want) {
      return null;
    }
    const current = book.spine[chapter];
    const dir = current ? current.href.replace(/[^/]*$/, "") : "";
    for (let index = 0; index < book.spine.length; index += 1) {
      const href = clean(book.spine[index].href);
      if (href === want || href === clean(dir + want) || href.endsWith(`/${want}`)) {
        return index;
      }
    }
    return null;
  }

  async function followLink(href) {
    if (!href || !book) {
      return;
    }
    const target = await engine.resolveLink(href).catch(() => null);
    if (target) {
      if (target.external) {
        setStatus(`外链：${href}`);
        return;
      }
      await layoutChapter(target.spine, { y: 0 });
      if (target.fragment) {
        await jumpToFragment(target.fragment);
      }
      return;
    }
    const [rawPath, fragment] = splitHref(href);
    if (!rawPath) {
      await jumpToFragment(fragment);
      return;
    }
    const index = spineIndexOfPath(rawPath);
    if (index === null) {
      setStatus(`外链或未知目标：${href}`);
      return;
    }
    await layoutChapter(index, { y: 0 });
    if (fragment) {
      await jumpToFragment(fragment);
    }
  }

  async function jumpToFragment(fragment) {
    const found = await engine.viewAnchor(chapter, fragment).catch(() => null);
    if (found && found.spine !== 0xffffffff) {
      await applyPosition(found);
      return;
    }
    const line = await engine.fragmentLine(fragment).catch(() => null);
    if (line === null || line === undefined) {
      setStatus(`找不到锚点 #${fragment}`);
      return;
    }
    await jumpToLine(line);
  }

  async function jumpToLine(line) {
    if (animating || turn) {
      cancelAnimation();
    }
    const found = await engine.viewLine(chapter, line).catch(() => null);
    if (!found || found.spine === 0xffffffff) {
      setStatus("锚点不在本章");
      return;
    }
    await applyPosition(found);
  }

  const selection = createSelection({
    canvas,
    geometry: () => {
      if (settings.mode === "scroll") {
        const dims = layoutDims();
        return { width: dims.width, height: dims.height };
      }
      if (!layout || !layout.pages[page]) {
        return null;
      }
      const info = layout.pages[page];
      return {
        width: info.size.w + info.inset.left + info.inset.right,
        height: info.size.h + info.inset.top + info.inset.bottom,
      };
    },
    hit: async (x, y) => {
      if (settings.mode === "scroll") {
        const hit = await engine.viewHit(pos.spine, pos.y, x, y).catch(() => null);
        return hit && hit.ok ? { spine: hit.spine, line: hit.line, byte: hit.byte } : null;
      }
      const hit = await engine.hit(page, x, y).catch(() => null);
      return hit ? { spine: chapter, line: hit.line, byte: hit.byte } : null;
    },
    select: async (a, b) => {
      if (!a || !b || a.spine !== b.spine) {
        return { rects: [], text: "" };
      }
      if (settings.mode === "scroll") {
        const result = await engine.viewSelection(a.spine, a, b);
        return {
          rects: result.rects.map((rect) => ({
            x: rect.x,
            y: rect.y - pos.y,
            w: rect.w,
            h: rect.h,
          })),
          text: result.text,
        };
      }
      const result = await engine.selection(a, b);
      return {
        rects: result.rects
          .filter((rect) => rect.page === page)
          .map((rect) => ({ x: rect.x, y: rect.y, w: rect.w, h: rect.h })),
        text: result.text,
      };
    },
    linkAt: async (x, y) => {
      if (settings.mode === "scroll") {
        return engine.viewLinkAt(pos.spine, pos.y, x, y).catch(() => null);
      }
      return engine.linkAt(page, x, y).catch(() => null);
    },
    onLink: (href) => {
      followLink(href).catch((error) => setStatus(String(error.message || error)));
    },
    onTap: (event) => {
      // 左/右 30% 翻页，中间 40% 显示/隐藏工具栏。
      const box = canvas.getBoundingClientRect();
      if (event && box && box.width > 0) {
        const ratio = (event.clientX - box.left) / box.width;
        if (ratio < 0.3) {
          prevPage();
          return;
        }
        if (ratio > 0.7) {
          nextPage();
          return;
        }
      }
      if (isNarrowView()) {
        toggleChrome();
      }
    },
    onSwipe: (direction) => {
      if (direction === "next") {
        nextPage();
      } else {
        prevPage();
      }
    },
    onSwipeStart: (direction) => beginSwipe(direction),
    onSwipeMove: (dx) => applySwipeDrag(dx),
    onSwipeEnd: (dx, dt) => endSwipe(dx, dt),
    onSwipeCancel: () => cancelSwipe(),
    setStatus,
    onChange: () => {
      paintSelection();
    },
  });

  // ---- 字体 ---------------------------------------------------------------

  // 主线程也要有同一套内嵌字体：Worker 的 measureText 用 `self.fonts`，
  // 主线程 Canvas2D 绘制用 `document.fonts`。EPUB 内嵌字体按原字节注册成
  // FontFace，不走网络、也不让 Rust 再解析一遍字体。
  async function installMainFontFaces(info, token) {
    const faces = Array.isArray(info && info.fonts) ? info.fonts : [];
    if (!faces.length || typeof FontFace !== "function" || !document.fonts) {
      return;
    }
    for (let index = 0; index < faces.length; index += 1) {
      if (token !== openToken) {
        return;
      }
      const meta = faces[index];
      try {
        const bytes = await engine.fontFaceBytes(index);
        if (!bytes || !bytes.length) {
          continue;
        }
        const face = new FontFace(meta.family, bytes, {
          weight: String(meta.weight || 400),
          style: meta.style || "normal",
        });
        await face.load();
        document.fonts.add(face);
      } catch (error) {
        console.warn("内嵌字体加载失败", meta && meta.family, error);
      }
    }
  }

  // ---- 设置 ---------------------------------------------------------------

  function applyTheme(theme) {
    if (!document.body) {
      return;
    }
    document.body.classList.remove("theme-light", "theme-sepia", "theme-dark");
    document.body.classList.add(`theme-${theme}`);
  }

  function syncSettingsControls() {
    applyTheme(settings.theme);
    if (themeEl) {
      themeEl.value = settings.theme;
    }
    if (fontSizeEl) {
      fontSizeEl.value = String(settings.fontSize);
    }
    if (fontSizeLabelEl) {
      fontSizeLabelEl.textContent = `${Math.round(settings.fontSize)}px`;
    }
    if (boldEl) {
      boldEl.checked = Boolean(settings.bold);
    }
    if (lineHeightEl) {
      lineHeightEl.value = String(settings.lineHeight);
    }
    if (lineHeightLabelEl) {
      lineHeightLabelEl.textContent = `${Number(settings.lineHeight).toFixed(2)}×`;
    }
    if (letterSpacingEl) {
      letterSpacingEl.value = String(settings.letterSpacing);
    }
    if (letterSpacingLabelEl) {
      letterSpacingLabelEl.textContent = `${Number(settings.letterSpacing).toFixed(1)}px`;
    }
    if (marginEl) {
      marginEl.value = String(settings.margin);
    }
    if (marginLabelEl) {
      marginLabelEl.textContent = `${Math.round(settings.margin)}px`;
    }
    if (alignEl) {
      alignEl.value = settings.align;
    }
    if (animationEl) {
      animationEl.value = settings.animation;
    }
    if (modeEl) {
      modeEl.value = settings.mode;
    }
  }

  function normalizeSettings(input) {
    const next = { ...settings, ...input };
    next.fontSize = clamp(
      Math.round(Number(next.fontSize) || DEFAULT_SETTINGS.fontSize),
      12,
      36,
    );
    next.margin = clamp(Number(next.margin) || DEFAULT_SETTINGS.margin, 20, 120);
    next.bold = Boolean(next.bold);
    next.lineHeight = clamp(
      Number(next.lineHeight) || DEFAULT_SETTINGS.lineHeight,
      0.9,
      2.4,
    );
    next.letterSpacing = clamp(
      Number(next.letterSpacing) || 0,
      -2,
      6,
    );
    next.align = ALIGNS.includes(next.align) ? next.align : "book";
    if (!["none", "fade", "slide"].includes(next.animation)) {
      next.animation = DEFAULT_SETTINGS.animation;
    }
    if (!["light", "sepia", "dark"].includes(next.theme)) {
      next.theme = "light";
    }
    if (!["paged", "scroll"].includes(next.mode)) {
      next.mode = "paged";
    }
    return next;
  }

  async function applySettings(next, persist = true) {
    if (animating || turn) {
      cancelAnimation();
    }
    const merged = normalizeSettings(next);
    const layoutChanged =
      merged.fontSize !== settings.fontSize ||
      merged.margin !== settings.margin ||
      merged.lineHeight !== settings.lineHeight ||
      merged.letterSpacing !== settings.letterSpacing ||
      merged.align !== settings.align ||
      merged.mode !== settings.mode;
    const visualChanged = merged.bold !== settings.bold;
    settings = merged;
    syncSettingsControls();
    if (persist) {
      onSettingsChange({ ...settings });
    }
    if (layoutChanged && book) {
      await relayout();
    } else if (layout || viewSession) {
      if (visualChanged) {
        clearPageCache();
        if (settings.mode === "scroll") {
          invalidateViewTile();
        }
      }
      render();
    }
  }

  function setSettings(next) {
    settings = normalizeSettings(next);
    syncSettingsControls();
  }

  // ---- 事件 ---------------------------------------------------------------

  // 选区/翻页期间不要把工具栏从用户脚下抽走。
  canvas.addEventListener("pointerdown", clearChromeTimer);
  canvas.addEventListener(
    "wheel",
    (event) => {
      if (settings.mode !== "scroll" || !viewSession) {
        return;
      }
      event.preventDefault();
      nudgeView(event.deltaY);
    },
    { passive: false },
  );

  // 触屏竖向拖动：selection 让竖向手势直接滚动，而不是启动长按选区。
  let viewPan = null;
  canvas.addEventListener("pointerdown", (event) => {
    if (settings.mode === "scroll") {
      viewPan = { id: event.pointerId, y: event.clientY };
    }
  });
  canvas.addEventListener("pointermove", (event) => {
    if (!viewPan || !viewSession || event.pointerId !== viewPan.id) {
      return;
    }
    const dy = event.clientY - viewPan.y;
    if (Math.abs(dy) < 3) {
      return;
    }
    viewPan.y = event.clientY;
    nudgeView(-dy);
  });
  const endViewPan = (event) => {
    if (viewPan && event.pointerId === viewPan.id) {
      viewPan = null;
    }
  };
  canvas.addEventListener("pointerup", endViewPan);
  canvas.addEventListener("pointercancel", endViewPan);
  prevEl.addEventListener("click", prevPage);
  nextEl.addEventListener("click", nextPage);
  if (seekEl) {
    seekEl.addEventListener("change", () => {
      seekTo(Number(seekEl.value) / 1000).catch((error) => setStatus(String(error.message || error)));
    });
  }
  if (tocToggleEl) {
    tocToggleEl.addEventListener("click", () => {
      if (document.body) {
        document.body.classList.toggle("toc-open");
        document.body.classList.remove("settings-open", "search-open");
      }
    });
  }
  if (tocCloseEl) {
    tocCloseEl.addEventListener("click", closePanelsAndRead);
  }
  if (searchToggleEl) {
    searchToggleEl.addEventListener("click", () => {
      setSearchOpen(!hasClass("search-open"));
    });
  }
  if (searchCloseEl) {
    searchCloseEl.addEventListener("click", closePanelsAndRead);
  }
  if (searchInputEl) {
    searchInputEl.addEventListener("input", scheduleSearch);
    searchInputEl.addEventListener("keydown", (event) => {
      if (event.key !== "Enter") {
        return;
      }
      event.preventDefault();
      if (searchTimer) {
        clearTimeout(searchTimer);
        searchTimer = 0;
      }
      const query = searchQuery();
      if (query) {
        runSearch(query).catch((error) => setStatus(String(error.message || error)));
      }
    });
  }
  if (backdropEl) {
    backdropEl.addEventListener("click", closePanelsAndRead);
  }
  if (settingsToggleEl) {
    settingsToggleEl.addEventListener("click", () => {
      if (document.body) {
        document.body.classList.toggle("settings-open");
        document.body.classList.remove("toc-open", "search-open");
      }
    });
  }
  if (settingsCloseEl) {
    settingsCloseEl.addEventListener("click", closePanelsAndRead);
  }
  for (const bar of [element("reader-top"), element("reader-bottom")]) {
    if (!bar) {
      continue;
    }
    bar.addEventListener("pointerdown", clearChromeTimer);
    bar.addEventListener("pointerup", () => scheduleChromeHide(4200));
  }
  if (backEl) {
    backEl.addEventListener("click", () => {
      close();
      onBack();
    });
  }
  if (themeEl) {
    themeEl.addEventListener("change", () => {
      applySettings({ theme: themeEl.value }).catch(() => {});
    });
  }
  if (fontSizeEl) {
    fontSizeEl.addEventListener("input", () => {
      if (fontSizeLabelEl) {
        fontSizeLabelEl.textContent = `${Math.round(Number(fontSizeEl.value))}px`;
      }
    });
    fontSizeEl.addEventListener("change", () => {
      applySettings({ fontSize: Number(fontSizeEl.value) }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  if (boldEl) {
    boldEl.addEventListener("change", () => {
      applySettings({ bold: boldEl.checked }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  if (lineHeightEl) {
    lineHeightEl.addEventListener("input", () => {
      if (lineHeightLabelEl) {
        lineHeightLabelEl.textContent = `${Number(lineHeightEl.value).toFixed(2)}×`;
      }
    });
    lineHeightEl.addEventListener("change", () => {
      applySettings({ lineHeight: Number(lineHeightEl.value) }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  if (letterSpacingEl) {
    letterSpacingEl.addEventListener("input", () => {
      if (letterSpacingLabelEl) {
        letterSpacingLabelEl.textContent = `${Number(letterSpacingEl.value).toFixed(1)}px`;
      }
    });
    letterSpacingEl.addEventListener("change", () => {
      applySettings({ letterSpacing: Number(letterSpacingEl.value) }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  if (alignEl) {
    alignEl.addEventListener("change", () => {
      applySettings({ align: alignEl.value }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  if (animationEl) {
    animationEl.addEventListener("change", () => {
      applySettings({ animation: animationEl.value }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  if (modeEl) {
    modeEl.addEventListener("change", () => {
      applySettings({ mode: modeEl.value }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  if (marginEl) {
    marginEl.addEventListener("input", () => {
      if (marginLabelEl) {
        marginLabelEl.textContent = `${Math.round(Number(marginEl.value))}px`;
      }
    });
    marginEl.addEventListener("change", () => {
      applySettings({ margin: Number(marginEl.value) }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  if (settingsResetEl) {
    settingsResetEl.addEventListener("click", () => {
      applySettings({ ...DEFAULT_SETTINGS }).catch((error) =>
        setStatus(String(error.message || error)),
      );
    });
  }
  // ---- 对外 API -----------------------------------------------------------

  async function open(record, bytes) {
    if (busy) {
      throw new Error("正在处理上一本书");
    }
    cancelAnimation();
    busy = true;
    const token = ++openToken;
    try {
      setStatus("正在打开");
      const raw = bytes ? toBytes(bytes) : toBytes(await store.getBookData(record.id));
      if (!raw || !raw.length) {
        throw new Error("书籍数据不存在");
      }
      // 开书只在 worker 里发生一次：`Engine` 在那边成为唯一权威，主线程拿
      // 元数据（目录/章节/内嵌字体表）就够画界面了。
      let openedText = "";
      if (record.format === "txt") {
        openedText = decodeText(raw);
        if (!openedText.trim()) {
          throw new Error("TXT 内容为空");
        }
      }
      const opened = await engine.open(
        record.format === "txt"
          ? { kind: "txt", text: openedText, name: record.name || record.title || "untitled.txt" }
          : { kind: "epub", bytes: raw },
      );
      const info = opened.book;
      book = info;
      currentRecord = record;
      baseFontSize = Number(opened.baseFontSize) || DEFAULT_SETTINGS.fontSize;
      chapter = 0;
      page = 0;
      layout = null;
      viewSession = null;
      viewDims = null;
      pos = { spine: 0, y: 0 };
      viewPercent = 0;
      viewChapterHeight = 0;
      viewToken += 1;
      viewIrs = new Map();
      viewTiles = new Map();
      viewTilePending = new Set();
      viewPrefetchPending = new Set();
      viewPrefetchDone = new Set();
      layoutDimsUsed = null;
      searchToken += 1;
      if (searchTimer) {
        clearTimeout(searchTimer);
        searchTimer = 0;
      }
      if (searchInputEl) {
        searchInputEl.value = "";
      }
      renderSearchResults("", null);
      setChromeHidden(isNarrowView());
      await installMainFontFaces(info, token);
      if (token !== openToken) {
        return info;
      }
      await updateBook();
      const progress = await Promise.resolve(store.getProgress(record.id)).catch(() => null);
      let target = 0;
      let startChapter = 0;
      if (progress && Number.isInteger(progress.spine)) {
        startChapter = clamp(progress.spine, 0, book.spine.length - 1);
        target = progress;
      } else if (record && Number.isInteger(record.spine) && record.spine > 0) {
        startChapter = clamp(record.spine, 0, book.spine.length - 1);
      }
      if (token !== openToken) {
        return info;
      }
      await layoutChapter(startChapter, target);
      setStatus("就绪");
      onLoaded(info, record);
      if (isNarrowView()) {
        showHint("轻点页面显示工具栏");
      }
      return info;
    } finally {
      busy = false;
    }
  }

  function close() {
    openToken += 1;
    cancelAnimation();
    clearChromeTimer();
    hideHint();
    saveProgress();
    selection.clear();
    closePanels();
    if (document.body) {
      document.body.classList.remove("chrome-hidden");
    }
    book = null;
    currentRecord = null;
    layout = null;
    viewSession = null;
    viewDims = null;
    pos = { spine: 0, y: 0 };
    viewPercent = 0;
    viewToken += 1;
    viewIrs = new Map();
    viewTiles = new Map();
    viewTilePending = new Set();
    viewPrefetchPending = new Set();
    viewPrefetchDone = new Set();
    searchToken += 1;
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = 0;
    }
    clearPageCache();
    layoutDimsUsed = null;
  }

  function refresh() {
    if (!layout && !viewSession) {
      return;
    }
    if (!sameDims(layoutDims(), layoutDimsUsed)) {
      relayout().catch((error) => setStatus(String(error.message || error)));
      return;
    }
    render();
  }

  return {
    /** 预热引擎（wasm 在 worker 里实例化）。 */
    ready: () => engine.ready(),
    open,
    close,
    refresh,
    nextPage,
    prevPage,
    applySettings,
    setSettings,
    getSettings: () => ({ ...settings }),
    saveProgress,
    toggleChrome,
    isOpen: () => Boolean(book),
  };
}
