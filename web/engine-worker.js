// 引擎 worker：wasm 实例（一个 `ebook_reader::Engine`）活在这个线程里。
//
// 新路径只做 layout：字体度量由 `browserFont` 在运行时用 Canvas/OffscreenCanvas
// 从浏览器自带字体测量出来喂给 wasm；主线程从 IR 直接用 Canvas2D 画字。
// 这里不再注册字体文件、不再光栅化位图。

import init, {
  eb_base_font_size,
  eb_font_face_bytes,
  eb_font_face_count,
  eb_font_face_meta,
  eb_view_advance,
  eb_view_anchor,
  eb_view_begin,
  eb_view_chapter,
  eb_view_fragment_line,
  eb_view_hit,
  eb_view_image,
  eb_view_ir,
  eb_view_line,
  eb_view_link_at,
  eb_view_normalize,
  eb_view_page_meta,
  eb_view_pos_at_offset,
  eb_view_progress,
  eb_view_resolve_link,
  eb_view_selection,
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
  decodeResolvedLink,
  decodeSearch,
  decodeSelection,
  decodeToc,
} from "./decode.js";
import { installBrowserFont } from "./browser-font.js";

installBrowserFont();

let ready = null;

function ensure() {
  if (!ready) {
    ready = init();
  }
  return ready;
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

// 把 EPUB 内嵌字体注册进 Worker 的字体集，让 OffscreenCanvas 的 measureText
// 与主线程 document.fonts 使用同一套字体。系统字体书 `count == 0`，无事发生。
async function registerWorkerFontFaces() {
  const count = eb_font_face_count();
  let loaded = 0;
  let error = "";
  if (!count || typeof FontFace !== "function" || !self.fonts) {
    return { loaded, error };
  }
  for (let index = 0; index < count; index += 1) {
    try {
      const meta = JSON.parse(eb_font_face_meta(index) || "null");
      if (!meta) continue;
      const bytes = eb_font_face_bytes(index);
      if (!bytes || !bytes.length) continue;
      const face = new FontFace(meta.family, bytes, {
        weight: String(meta.weight || 400),
        style: meta.style || "normal",
      });
      await face.load();
      self.fonts.add(face);
      loaded += 1;
    } catch (err) {
      error = String((err && err.message) || err || "字体加载失败");
    }
  }
  return { loaded, error };
}

// 分页是 `(spine, y)` 的投影：worker 记住当前章和每页起点。
let activeSpine = 0;
let chapterHeight = 0;
let pageStarts = [0];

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

function layoutChapter(params) {
  activeSpine = params.spine;
  const chapter = JSON.parse(eb_view_chapter(params.spine));
  if (!chapter || chapter.ok === false) {
    throw new Error(chapter && chapter.error ? chapter.error : "排版失败");
  }
  chapterHeight = Number(chapter.height) || 0;
  const pages = rememberPages(readPages(eb_view_page_meta(params.spine)));
  const payload = JSON.parse(eb_view_ir(params.spine));
  if (!payload || !payload.ir) {
    throw new Error("排版结果读取失败");
  }
  return { pages, ir: payload.ir, fonts: payload.fonts || [] };
}

function transferableBytes(bytes) {
  if (!bytes || !bytes.length) {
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
  async open(msg) {
    const info =
      msg.kind === "txt"
        ? eb_open_text(msg.text || "", msg.name || "untitled.txt")
        : eb_open(bytesOf(msg.bytes));
    const book = JSON.parse(info);
    if (book.error) {
      throw new Error(book.error);
    }
    const faces = await registerWorkerFontFaces();
    return {
      value: {
        book,
        baseFontSize: Number(eb_base_font_size()) || 0,
        faces,
      },
    };
  },
  layout(msg) {
    const value = layoutChapter(msg);
    return { value, transfer: [value.pages.values.buffer] };
  },
  contentHeight() {
    return { value: chapterHeight };
  },
  viewIR(msg) {
    activeSpine = msg.spine;
    const payload = JSON.parse(eb_view_ir(msg.spine));
    if (!payload || !payload.ir) {
      throw new Error("排版结果读取失败");
    }
    return { value: payload };
  },
  viewImage(msg) {
    return transferableBytes(eb_view_image(msg.spine, msg.imageId));
  },
  fontFaceBytes(msg) {
    return transferableBytes(eb_font_face_bytes(msg.index));
  },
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
  resolveLink(msg) {
    return { value: decodeResolvedLink(eb_view_resolve_link(activeSpine, msg.href)) };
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
