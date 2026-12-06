import { readFileSync, readdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { decodeLayout, decodeSelection } from "../web/decode.js";
import { encodeLayout } from "../web/encode.js";

const HERE = dirname(fileURLToPath(import.meta.url));
const GOLDEN_DIR = resolve(HERE, "golden");

function compare(name, bytes) {
  const layout = decodeLayout(bytes);
  const again = encodeLayout(layout);
  if (again.length !== bytes.length) {
    return `length ${again.length} != ${bytes.length}`;
  }
  for (let i = 0; i < bytes.length; i += 1) {
    if (again[i] !== bytes[i]) {
      return `byte ${i}: ${again[i]} != ${bytes[i]}`;
    }
  }
  checkSpans(name, layout);
  checkFields(name, layout);
  return null;
}

// 往返不验证字段含义：两侧字段顺序错得一样也会逐字节还原。
// 所以这里对新增字段的语义做最小断言，防止 decode/encode 一起跑偏。
function checkFields(name, layout) {
  const { major, minor } = layout.version;
  if (major !== 2 || minor !== 0) {
    throw new Error(`${name}: IR version ${major}.${minor}, want 2.0`);
  }
  if (typeof layout.content_height !== "number" || !Number.isFinite(layout.content_height)) {
    throw new Error(`${name}: content_height is not a finite number`);
  }
  if (typeof layout.pages_truncated !== "boolean") {
    throw new Error(`${name}: pages_truncated is not a boolean`);
  }
  if (!Array.isArray(layout.shifts)) {
    throw new Error(`${name}: shifts is not an array`);
  }

  const glyphs = layout.display.glyphs;
  for (let i = 0; i < layout.runs.lines.length; i += 1) {
    const line = layout.runs.lines[i];
    if (line.glyphs.start + line.glyphs.len > glyphs.length) {
      throw new Error(`${name}: line ${i} glyph span overflows ${glyphs.length} glyphs`);
    }
    for (let g = line.glyphs.start; g < line.glyphs.start + line.glyphs.len; g += 1) {
      const ch = glyphs[g].ch;
      if (ch >= line.src.len) {
        throw new Error(`${name}: line ${i} glyph ${g} ch ${ch} outside src ${line.src.len}`);
      }
    }
    if (line.node > 0xffffffff) {
      throw new Error(`${name}: line ${i} node ${line.node} out of range`);
    }
  }

  for (const op of layout.display.ops) {
    if (op.type !== "link") {
      continue;
    }
    if (typeof op.href !== "string" || op.href.length === 0) {
      throw new Error(`${name}: link op without href`);
    }
    if (!(op.rect.w > 0 && op.rect.h > 0)) {
      throw new Error(`${name}: link op with empty rect`);
    }
  }

  for (const issue of layout.issues) {
    if (!Number.isInteger(issue.code) || issue.code < 0 || issue.code > 6) {
      throw new Error(`${name}: issue with unknown code ${issue.code}`);
    }
    if (issue.detail !== null && typeof issue.detail !== "string") {
      throw new Error(`${name}: issue detail is not a string`);
    }
  }

  if (typeof layout.truncated !== "boolean") {
    throw new Error(`${name}: truncated flag is not a boolean`);
  }
  if (!Array.isArray(layout.blocks)) {
    throw new Error(`${name}: blocks is not an array`);
  }
  for (const block of layout.blocks) {
    if (!Number.isInteger(block.node) || block.node < 0) {
      throw new Error(`${name}: block node is not a u32`);
    }
    if (!Number.isInteger(block.lines) || block.lines < 0) {
      throw new Error(`${name}: block lines is not a u32`);
    }
    if (!Number.isInteger(block.depth) || block.depth < 0) {
      throw new Error(`${name}: block depth is not a u16`);
    }
  }
}

function checkSpans(name, layout) {
  const lines = layout.runs.lines.length;
  let end = 0;
  for (const page of layout.pages) {
    if (page.lines.start < end) {
      throw new Error(`${name}: page ${page.index} lines overlap`);
    }
    end = page.lines.start + page.lines.len;
    if (end > lines) {
      throw new Error(`${name}: page ${page.index} lines overflow`);
    }
    if (page.shifts.start + page.shifts.len > layout.shifts.length) {
      throw new Error(`${name}: page ${page.index} shifts overflow`);
    }
  }
  if (end !== lines) {
    throw new Error(`${name}: pages cover ${end} lines of ${lines}`);
  }
}

// 合成一份带 link op / 字形偏移 / 诊断条目的布局，验证 encode↔decode 对新增字段诚实。
// golden 里暂时没有 link（格式层还没填 `Node.link`），所以这一段是 link 解码的唯一覆盖。
function selfCheck() {
  const layout = {
    header: { major: 2, minor: 0 },
    version: { major: 2, minor: 0 },
    spine: 0,
    content_height: 200,
    pages: [{
      index: 0,
      origin: { x: 0, y: 100 },
      size: { w: 80, h: 100 },
      inset: { top: 8, right: 8, bottom: 8, left: 8 },
      lines: { start: 0, len: 1 },
      shifts: { start: 0, len: 0 },
      anchor: null,
    }],
    shifts: [],
    pages_truncated: false,
    display: {
      ops: [
        {
          type: "glyphRun",
          run: {
            font: 2,
            size: 12,
            color: { r: 0, g: 0, b: 0, a: 255 },
            origin: { x: 10, y: 20 },
            glyphs: { start: 0, len: 1 },
            text: "x",
            dir: 0,
            rotate: 0,
            weight: 700,
            style: 1,
            underline: true,
          },
        },
        { type: "link", rect: { x: 10, y: 20, w: 8, h: 16 }, href: "ch2.xhtml#n" },
      ],
      glyphs: [{ gid: 7, dx: 8, dy: 0, ch: 3 }],
    },
    runs: {
      lines: [{
        rect: { x: 10, y: 20, w: 8, h: 16 },
        baseline: 32,
        dir: 0,
        src: { start: 5, len: 6 },
        anchor: { spine: 0, path: [1, 2], offset: 5 },
        glyphs: { start: 0, len: 1 },
        node: 9,
      }],
    },
    blocks: [{
      node: 9,
      rect: { x: 10, y: 20, w: 8, h: 16 },
      anchor: { spine: 0, path: [1, 2], offset: 5 },
      lines: 1,
      depth: 2,
    }],
    dirty: [],
    issues: [{ node: 4, code: 3, detail: "image pending" }],
    truncated: true,
  };
  const bytes = encodeLayout(layout);
  const again = decodeLayout(bytes);
  checkFields("synthetic", again);
  checkSpans("synthetic", again);
  const diff = (want, got, what) => {
    if (JSON.stringify(want) !== JSON.stringify(got)) {
      throw new Error(`synthetic: ${what} ${JSON.stringify(got)} != ${JSON.stringify(want)}`);
    }
  };
  diff(layout.display.ops, again.display.ops, "ops");
  diff(layout.display.glyphs, again.display.glyphs, "glyphs");
  diff(layout.runs.lines, again.runs.lines, "lines");
  diff(layout.blocks, again.blocks, "blocks");
  diff(layout.issues, again.issues, "issues");
  diff(layout.truncated, again.truncated, "truncated");
  const reencoded = encodeLayout(again);
  if (reencoded.length !== bytes.length) {
    throw new Error(`synthetic: re-encode length ${reencoded.length} != ${bytes.length}`);
  }
  for (let i = 0; i < bytes.length; i += 1) {
    if (reencoded[i] !== bytes[i]) {
      throw new Error(`synthetic: re-encode byte ${i} differs`);
    }
  }
  console.log(`contract ok: synthetic link/issue round-trip (${bytes.length} bytes)`);
}

// 交互导出（view_hit / view_link_at / view_selection / view_progress）的往返检查。
// 需要 ./web/build.sh 产出的 wasm 包；没构建就跳过，不把 contract 变成构建前置。
async function interactionSelfCheck() {
  let wasm;
  try {
    wasm = await import(new URL("../web/pkg/ebook_web.js", import.meta.url).href);
  } catch (error) {
    console.log(`contract skip: web/pkg not built (${error.message.split("\n")[0]}) — run ./web/build.sh`);
    return null;
  }
  const raw = readFileSync(resolve(HERE, "../web/pkg/ebook_web_bg.wasm"));
  await wasm.default({ module_or_path: raw });

  const text = "hello world hello world hello world hello world hello world";
  const layout = decodeLayout(wasm.eb_layout_text(text, 200, 300, 40));
  if (layout.runs.lines.length < 2) {
    throw new Error(`interaction: text layout has ${layout.runs.lines.length} line(s)`);
  }
  wasm.eb_open_text(text, "interaction.txt");
  if (wasm.eb_view_begin(200, 300, 40, 40, 40, 40, 1, 1, 0, 0) < 0) {
    throw new Error("interaction: view_begin failed");
  }
  const chapter = JSON.parse(wasm.eb_view_chapter(0));
  if (!chapter.ok || !(chapter.height > 0)) {
    throw new Error(`interaction: view_chapter ${JSON.stringify(chapter)}`);
  }
  const meta = new Uint8Array(wasm.eb_view_page_meta(0));
  const count = new DataView(meta.buffer, meta.byteOffset, 4).getUint32(0, true);
  if (!count) {
    throw new Error("interaction: no pages");
  }
  const values = new DataView(meta.buffer, meta.byteOffset + 4, count * 40);
  const at = (index) => values.getFloat32(index * 4, true);
  const pageStart = at(0);
  const left = at(3);
  const top = at(6);

  const hit = JSON.parse(wasm.eb_view_hit(0, pageStart, left + 2, top + 5));
  if (!hit.ok) {
    throw new Error(`interaction: hit ${JSON.stringify(hit)}`);
  }
  // txt 没有 <a href>，所以链接查询必须是 null 而不是空字符串。
  const link = JSON.parse(wasm.eb_view_link_at(0, pageStart, left + 2, top + 5));
  if (link.href !== null) {
    throw new Error(`interaction: unexpected link ${JSON.stringify(link)}`);
  }

  const byte0 = hit.byte;
  const byte1 = byte0 + 1;
  const line = hit.line;
  const sel = decodeSelection(JSON.parse(wasm.eb_view_selection(0, line, byte0, line, byte1)));
  if (sel.text.length !== 1 || sel.rects.length !== 1) {
    throw new Error(`interaction: selection ${JSON.stringify(sel)}`);
  }
  const rect = sel.rects[0];
  if (rect.page !== 0 || !(rect.w > 0 && rect.h > 0)) {
    throw new Error(`interaction: selection rect ${JSON.stringify(rect)}`);
  }
  const inside = JSON.parse(
    wasm.eb_view_hit(0, pageStart, rect.x + rect.w / 2, rect.y - pageStart + rect.h / 2),
  );
  if (!inside.ok || inside.line !== line || inside.byte < byte0 || inside.byte > byte1) {
    throw new Error(`interaction: hit inside selection rect ${JSON.stringify(inside)}`);
  }
  const reversed = decodeSelection(
    JSON.parse(wasm.eb_view_selection(0, line, byte1, line, byte0)),
  );
  if (reversed.text !== sel.text || JSON.stringify(reversed.rects) !== JSON.stringify(sel.rects)) {
    throw new Error("interaction: reversed selection differs from forward selection");
  }

  const start = wasm.eb_view_progress(0, 0);
  const end = wasm.eb_view_progress(0, chapter.height);
  if (!(start >= 0 && start <= end && Math.abs(end - 1) < 1e-6)) {
    throw new Error(`interaction: progress ${start}..${end}`);
  }
  console.log(`contract ok: interaction hit/link/selection/progress (${layout.runs.lines.length} lines)`);
  return null;
}

// 选区交互模块（web/selection.js）不依赖 DOM 也能驱动：喂一个假 canvas 和
// hit/select/linkAt 回调，验证拖动→矩形→高亮、点击→链接、clear 后不残留。
async function selectionModuleSelfCheck() {
  const { createSelection } = await import(new URL("../web/selection.js", import.meta.url).href);
  const listeners = new Map();
  const canvas = {
    addEventListener(type, handler) {
      if (!listeners.has(type)) {
        listeners.set(type, []);
      }
      listeners.get(type).push(handler);
    },
    getBoundingClientRect() {
      return { left: 0, top: 0, width: 100, height: 100 };
    },
    setPointerCapture() {},
  };
  const fire = (type, event) => {
    for (const handler of listeners.get(type) || []) {
      handler({ button: 0, pointerId: 1, pointerType: "mouse", preventDefault() {}, ...event });
    }
  };
  let linked = null;
  let swiped = null;
  const geometry = () => ({ width: 100, height: 100 });
  const location = (x) => ({ spine: 0, line: 0, byte: Math.max(0, Math.min(9, Math.floor(x / 10))) });
  const selection = createSelection({
    canvas,
    geometry,
    hit: (x) => location(x),
    select: (a, b) => {
      const lo = Math.min(a.byte, b.byte);
      const hi = Math.max(a.byte, b.byte);
      return { rects: [{ x: lo * 10, y: 0, w: (hi - lo) * 10, h: 10 }], text: "x".repeat(hi - lo) };
    },
    linkAt: () => "ch2.xhtml#n",
    onLink: (href) => {
      linked = href;
    },
    onSwipe: (direction) => {
      swiped = direction;
    },
    setStatus: () => {},
    onChange: () => {},
  });

  // 引擎查询是异步的（worker RPC），宿主只保证「一次拖动 = 一次查询」，
  // 所以这里按真实节奏等一轮事件循环再断言。
  const settle = () => new Promise((done) => setTimeout(done, 30));

  // 拖动：x=10 → byte 1，x=40 → byte 4。
  fire("pointerdown", { clientX: 10, clientY: 10 });
  await settle();
  fire("pointermove", { clientX: 40, clientY: 10 });
  await settle();
  fire("pointerup", { clientX: 40, clientY: 10 });
  await settle();
  if (!selection.active() || selection.text() !== "xxx") {
    throw new Error(`selection module: drag ${JSON.stringify({ active: selection.active(), text: selection.text() })}`);
  }
  let painted = 0;
  const ctx = {
    save() {},
    restore() {},
    fillRect(x, y, w, h) {
      painted += 1;
      if (x !== 10 || y !== 0 || w !== 30 || h !== 10) {
        throw new Error(`selection module: rect ${x},${y},${w},${h}`);
      }
    },
  };
  selection.draw(ctx);
  if (painted !== 1) {
    throw new Error(`selection module: painted ${painted} rects`);
  }

  // 不动鼠标地按下/抬起 = 点击链接。
  selection.clear();
  if (selection.active()) {
    throw new Error("selection module: clear left rects behind");
  }
  fire("pointerdown", { clientX: 10, clientY: 10 });
  await settle();
  fire("pointerup", { clientX: 10, clientY: 10 });
  await settle();
  if (linked !== "ch2.xhtml#n") {
    throw new Error(`selection module: link click ${linked}`);
  }

  // 触屏横向滑动：左滑翻下一页，不应再触发点击。
  linked = null;
  swiped = null;
  fire("pointerdown", { clientX: 90, clientY: 10, pointerType: "touch" });
  fire("pointermove", { clientX: 40, clientY: 12, pointerType: "touch" });
  await settle();
  fire("pointerup", { clientX: 40, clientY: 12, pointerType: "touch" });
  await settle();
  if (swiped !== "next" || linked !== null) {
    throw new Error(`selection module: swipe ${swiped}, link ${linked}`);
  }
  console.log("contract ok: selection module drag/overlay/link-click/swipe");
}

const names = process.argv.length > 2
  ? process.argv.slice(2)
  : readdirSync(GOLDEN_DIR).filter((n) => n.endsWith(".ir")).sort().map((n) => resolve(GOLDEN_DIR, n));

let failed = 0;
try {
  selfCheck();
} catch (error) {
  console.error(`contract broken: ${error.message}`);
  failed += 1;
}
try {
  await interactionSelfCheck();
} catch (error) {
  console.error(`contract broken: ${error.message}`);
  failed += 1;
}
try {
  await selectionModuleSelfCheck();
} catch (error) {
  console.error(`contract broken: ${error.message}`);
  failed += 1;
}
for (const path of names) {
  const bytes = readFileSync(path);
  const problem = compare(path, bytes);
  if (problem) {
    console.error(`contract broken: ${path}: ${problem}`);
    failed += 1;
  } else {
    console.log(`contract ok: ${path} (${bytes.length} bytes round-trip)`);
  }
}

if (failed > 0) {
  process.exit(1);
}
