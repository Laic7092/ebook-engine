// 引擎 worker：整个 wasm 实例（一个 `ebook_reader::Engine`）只活在这个线程里。
//
// 主线程不 import wasm 了：开书、注册字体、排版、整页光栅、命中/选区/链接
// 查询都在这里完成，回去的只有页元数据、位图和已经校验过的对象。这样开书
// 只解析一次、字体只注册一次，切章时主线程没有解析/排版/光栅的长任务。
//
// 消息按到达顺序串行处理（`chain`）：排版和取位图之间不会插进别的请求，
// 否则位图可能读到上一章的排版状态。

import init, {
  eb_base_font_size,
  eb_font,
  eb_font_count,
  eb_font_error,
  eb_font_face,
  eb_font_face_count,
  eb_font_reset,
  eb_view_advance,
  eb_view_anchor,
  eb_view_begin,
  eb_view_bitmap,
  eb_view_chapter,
  eb_view_fragment_line,
  eb_view_hit,
  eb_view_line,
  eb_view_link_at,
  eb_view_normalize,
  eb_view_page_meta,
  eb_view_pos_at_offset,
  eb_view_prefetch,
  eb_view_progress,
  eb_view_resolve_link,
  eb_view_selection,
  eb_view_tile,
  eb_view_total_estimate,
  eb_last_error,
  eb_open,
  eb_open_text,
  eb_search,
  eb_search_locate,
  eb_toc,
} from "./pkg/ebook_web.js";
import {
  decodeLink,
  decodeProgress,
  decodeResolvedLink,
  decodeSearch,
  decodeSelection,
  decodeToc,
} from "./decode.js";
import { fingerprint } from "./text.js";

let ready = null;

function ensure() {
  if (!ready) {
    ready = init();
  }
  return ready;
}

function loadEmbeddedFaces() {
  const count = eb_font_face_count();
  let loaded = 0;
  let error = "";
  for (let index = 0; index < count; index += 1) {
    if (eb_font_face(index) === 0xffffffff) {
      error = eb_font_error() || error;
      continue;
    }
    loaded += 1;
  }
  return { loaded, error };
}

function bytesOf(value) {
  if (!value) {
    return new Uint8Array(0);
  }
  if (value instanceof Uint8Array) {
    return value;
  }
  if (value instanceof ArrayBuffer) {
    return new Uint8Array(value);
  }
  return new Uint8Array(value.buffer || value, value.byteOffset || 0, value.byteLength);
}

// 分页是 `(spine, y)` 的投影：worker 记住当前章和每页起点，旧的分页 UI
// 仍然只看到页号/页内坐标。
let activeSpine = 0;
let chapterHeight = 0;
let pageStarts = [0];

/** 页元数据：`[count] + 每页 10 个 f32`（`start` 在第一个）。 */
function readPages(buffer) {
  const bytes = new Uint8Array(buffer);
  if (bytes.length < 4) {
    return { count: 0, values: new Float32Array(0) };
  }
  const count = new DataView(bytes.buffer, bytes.byteOffset, 4).getUint32(0, true);
  const stride = 10;
  const values = new Float32Array(count * stride);
  const view = new DataView(bytes.buffer, bytes.byteOffset + 4, count * stride * 4);
  for (let index = 0; index < values.length; index += 1) {
    values[index] = view.getFloat32(index * 4, true);
  }
  return { count, values };
}

function rememberPages(meta) {
  pageStarts = [];
  for (let index = 0; index < meta.count; index += 1) {
    pageStarts.push(meta.values[index * 10] || 0);
  }
  if (!pageStarts.length) {
    pageStarts = [0];
  }
  return meta;
}

function layout(params) {
  activeSpine = params.spine;
  const chapter = JSON.parse(eb_view_chapter(params.spine));
  if (!chapter || chapter.ok === false) {
    throw new Error(chapter && chapter.error ? chapter.error : "排版失败");
  }
  chapterHeight = Number(chapter.height) || 0;
  return rememberPages(readPages(eb_view_page_meta(params.spine)));
}

/** 整页 RGBA：把引擎返回的那一块原样 `transfer` 回主线程。 */
function bitmap(msg) {
  const bytes = eb_view_bitmap(
    activeSpine,
    msg.page,
    msg.dpr,
    msg.ink || 0,
    msg.paper || 0,
    Boolean(msg.bold),
  );
  if (!bytes || bytes.length < 8) {
    return { value: null };
  }
  if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) {
    return { value: bytes, transfer: [bytes.buffer] };
  }
  const copy = bytes.slice();
  return { value: copy, transfer: [copy.buffer] };
}

const handlers = {
  /** 预热：只保证 wasm 实例化完成。 */
  ready() {
    return { value: true };
  },
  open(msg) {
    const info =
      msg.kind === "txt"
        ? eb_open_text(msg.text || "", msg.name || "untitled.txt")
        : eb_open(bytesOf(msg.bytes));
    const book = JSON.parse(info);
    if (book.error) {
      throw new Error(book.error);
    }
    let faces = { loaded: 0, error: "" };
    if (msg.loadEmbedded) {
      faces = loadEmbeddedFaces();
    }
    return {
      value: {
        book,
        baseFontSize: Number(eb_base_font_size()) || 0,
        faces,
      },
    };
  },
  font(msg) {
    const id = eb_font(bytesOf(msg.bytes));
    if (id === 0xffffffff) {
      throw new Error(eb_font_error() || "字体无法解析");
    }
    return { value: id };
  },
  fontFaces() {
    return { value: loadEmbeddedFaces() };
  },
  fontFace(msg) {
    const id = eb_font_face(msg.index);
    return { value: id === 0xffffffff ? null : id, error: eb_font_error() };
  },
  fontReset() {
    eb_font_reset();
    return { value: true };
  },
  fontCount() {
    return { value: eb_font_count() };
  },
  fontFaceCount() {
    return { value: eb_font_face_count() };
  },
  fontError() {
    return { value: eb_font_error() };
  },
  layout(msg) {
    const value = layout(msg);
    return { value, transfer: [value.values.buffer] };
  },
  contentHeight() {
    return { value: chapterHeight };
  },
  pageMeta() {
    const value = rememberPages(readPages(eb_view_page_meta(activeSpine)));
    return { value, transfer: [value.values.buffer] };
  },
  bitmap,
  hit(msg) {
    const y = pageStarts[msg.page] || 0;
    const hit = JSON.parse(eb_view_hit(activeSpine, y, msg.x, msg.y));
    return {
      value: hit.ok ? { page: msg.page, line: hit.line, byte: hit.byte } : null,
    };
  },
  selection(msg) {
    const value = JSON.parse(
      eb_view_selection(activeSpine, msg.a.line, msg.a.byte, msg.b.line, msg.b.byte),
    );
    const rects = [];
    for (const rect of value.rects || []) {
      let index = 0;
      for (let at = 0; at < pageStarts.length; at += 1) {
        if (rect.y >= pageStarts[at] - 0.5) {
          index = at;
        } else {
          break;
        }
      }
      rects.push({
        page: index,
        x: rect.x,
        y: rect.y - (pageStarts[index] || 0),
        w: rect.w,
        h: rect.h,
      });
    }
    return { value: { rects, text: value.text || "" } };
  },
  linkAt(msg) {
    const y = pageStarts[msg.page] || 0;
    return { value: decodeLink(eb_view_link_at(activeSpine, y, msg.x, msg.y)) };
  },
  progress(msg) {
    const y = pageStarts[msg.page] || 0;
    return { value: decodeProgress({ progress: eb_view_progress(activeSpine, y) }) };
  },
  toc() {
    return { value: decodeToc(eb_toc()) };
  },
  fragmentLine(msg) {
    const line = eb_view_fragment_line(activeSpine, msg.fragment);
    return { value: line === 0xffffffff ? null : line };
  },
  search(msg) {
    return { value: decodeSearch(eb_search(msg.query || "", msg.limit || 0)) };
  },
  searchLocate(msg) {
    const line = eb_search_locate(msg.spine, msg.node, msg.offset);
    return { value: line === 0xffffffff ? null : line };
  },
  viewBegin(msg) {
    const count = eb_view_begin(
      msg.width,
      msg.height,
      msg.left,
      msg.right,
      msg.top,
      msg.bottom,
      msg.fontScale,
      msg.lineScale,
      msg.letter,
      msg.align,
    );
    if (count < 0) {
      throw new Error(eb_last_error() || "连续流排版失败");
    }
    return { value: count };
  },
  viewChapter(msg) {
    const chapter = JSON.parse(eb_view_chapter(msg.spine));
    if (chapter && chapter.ok !== false) {
      activeSpine = msg.spine;
      chapterHeight = Number(chapter.height) || 0;
    }
    return { value: chapter };
  },
  viewTotalEstimate() {
    return { value: eb_view_total_estimate() };
  },
  viewProgress(msg) {
    return { value: eb_view_progress(msg.spine, msg.y) };
  },
  viewTile(msg) {
    const bytes = eb_view_tile(
      msg.spine,
      msg.y,
      msg.height,
      msg.dpr,
      msg.ink || 0,
      msg.paper || 0,
      Boolean(msg.bold),
    );
    if (!bytes || !bytes.length) {
      return { value: null };
    }
    if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) {
      return { value: bytes, transfer: [bytes.buffer] };
    }
    const copy = bytes.slice();
    return { value: copy, transfer: [copy.buffer] };
  },
  viewHit(msg) {
    return { value: JSON.parse(eb_view_hit(msg.spine, msg.y, msg.x, msg.viewportY)) };
  },
  viewLinkAt(msg) {
    return { value: decodeLink(eb_view_link_at(msg.spine, msg.y, msg.x, msg.viewportY)) };
  },
  viewSelection(msg) {
    return {
      value: decodeSelection(
        eb_view_selection(msg.spine, msg.a.line, msg.a.byte, msg.b.line, msg.b.byte),
      ),
    };
  },
  viewNormalize(msg) {
    return { value: JSON.parse(eb_view_normalize(msg.spine, msg.y)) };
  },
  viewAdvance(msg) {
    return { value: JSON.parse(eb_view_advance(msg.spine, msg.y, msg.dy)) };
  },
  viewPosAtOffset(msg) {
    return { value: JSON.parse(eb_view_pos_at_offset(msg.offset)) };
  },
  viewLine(msg) {
    return { value: JSON.parse(eb_view_line(msg.spine, msg.line)) };
  },
  viewAnchor(msg) {
    return { value: JSON.parse(eb_view_anchor(msg.spine, msg.fragment || "")) };
  },
  viewPrefetch(msg) {
    return { value: eb_view_prefetch(msg.spine, msg.y, msg.height, msg.dpr) };
  },
  resolveLink(msg) {
    return { value: decodeResolvedLink(eb_view_resolve_link(activeSpine, msg.href)) };
  },
  lastError() {
    return { value: eb_last_error() };
  },
  fingerprint(msg) {
    return { value: fingerprint(bytesOf(msg.bytes), msg.name || "") };
  },
};

function reply(id, body, transfer) {
  self.postMessage({ id, ...body }, transfer || []);
}

async function handle(msg) {
  const handler = handlers[msg.type];
  if (!handler) {
    reply(msg.id, { ok: false, error: `未知的引擎调用：${msg.type}` });
    return;
  }
  try {
    await ensure();
    const result = (await handler(msg)) || {};
    reply(msg.id, { ok: true, value: result.value, error: result.error }, result.transfer);
  } catch (error) {
    const message = String((error && error.message) || error || "引擎调用失败");
    reply(msg.id, { ok: false, error: message });
  }
}

let chain = Promise.resolve();

self.onmessage = (event) => {
  const msg = event.data || {};
  chain = chain.then(() => handle(msg)).catch(() => {});
};
