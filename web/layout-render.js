// 无光栅渲染器：直接读 layout IR，用 Canvas2D 的 fillText 逐字形绘制。
//
// 布局在 wasm 里只产出坐标；字体由浏览器自己解析（系统字体或 FontFace），
// 所以这里既不需要字体字节，也不需要引擎返回 RGBA 位图。

import { cssFont } from "./browser-font.js";

function rgba(color) {
  return `rgba(${color.r},${color.g},${color.b},${(color.a ?? 255) / 255})`;
}

function opKind(op) {
  return Object.keys(op)[0];
}

function opTop(kind, body) {
  if (kind === "GlyphRun") return body.origin.y;
  if (kind === "Rect" || kind === "Border" || kind === "Image" || kind === "Unresolved") {
    return body.rect.y;
  }
  if (kind === "Clip" || kind === "Link") return body.rect.y;
  return 0;
}

function inBand(kind, body, opts, band) {
  if (!band) return true;
  const paged = opts.pageIndex != null;
  if (kind === "GlyphRun") {
    const top = body.origin.y;
    if (paged) return top >= band[0] - 0.5 && top < band[1];
    const reach = Math.max(Math.abs(body.size), 1) * 2;
    return top + reach > band[0] && top - reach < band[1];
  }
  const rect = body.rect;
  if (paged) return rect.y >= band[0] - 0.5 && rect.y < band[1];
  return rect.y + rect.h > band[0] && rect.y < band[1];
}

function pageShift(ir, pageIndex, y) {
  const page = ir.pages[pageIndex];
  if (!page) return 0;
  const shifts = ir.shifts.slice(page.shifts.start, page.shifts.start + page.shifts.len);
  let dy = 0;
  for (const shift of shifts) {
    if (shift.y > y + 0.001) break;
    dy = shift.dy;
  }
  return dy;
}

const imageCanvases = new WeakMap();

function imageCanvas(image) {
  if (!image) return null;
  if (typeof image.getContext === "function") return image;
  if (typeof HTMLCanvasElement !== "undefined" && image instanceof HTMLCanvasElement) {
    return image;
  }
  if (typeof ImageBitmap !== "undefined" && image instanceof ImageBitmap) {
    return image;
  }
  if (typeof HTMLImageElement !== "undefined" && image instanceof HTMLImageElement) {
    return image;
  }
  if (typeof image.putImageData === "function") {
    const cached = imageCanvases.get(image);
    if (cached) return cached;
    const canvas = document.createElement("canvas");
    canvas.width = image.width;
    canvas.height = image.height;
    const ctx = canvas.getContext("2d");
    if (!ctx || typeof ctx.putImageData !== "function") return null;
    ctx.putImageData(image, 0, 0);
    imageCanvases.set(image, canvas);
    return canvas;
  }
  return null;
}

function drawImageOp(ctx, body, dx, dy, images) {
  const rect = body.rect;
  const image = images ? images.get(body.id) : null;
  const source = imageCanvas(image);
  ctx.save();
  ctx.beginPath();
  ctx.rect(rect.x + dx, rect.y + dy, rect.w, rect.h);
  ctx.clip();
  if (source && source.width && source.height) {
    let dw = rect.w;
    let dh = rect.h;
    let ox = rect.x + dx;
    let oy = rect.y + dy;
    if (body.fit !== "Fill") {
      const sx = rect.w / source.width;
      const sy = rect.h / source.height;
      const scale = body.fit === "Cover" ? Math.max(sx, sy) : Math.min(sx, sy);
      dw = source.width * scale;
      dh = source.height * scale;
      ox += (rect.w - dw) * 0.5;
      oy += (rect.h - dh) * 0.5;
    }
    ctx.drawImage(source, ox, oy, dw, dh);
  } else {
    // 图片还没到/解码失败：画虚线占位，与旧引擎的占位一致。
    ctx.strokeStyle = "#c8c4bc";
    ctx.lineWidth = 1;
    ctx.setLineDash([4, 4]);
    ctx.strokeRect(rect.x + dx, rect.y + dy, rect.w, rect.h);
    ctx.setLineDash([]);
  }
  ctx.restore();
}

function drawOps(ctx, ir, fonts, ops, opts, band, dx, dyBase, fixedShift) {
  const images = opts.images;
  for (const op of ops) {
    const kind = opKind(op);
    const body = op[kind];
    const shift = fixedShift ?? (opts.pageIndex != null
      ? pageShift(ir, opts.pageIndex, opTop(kind, body))
      : 0);
    const dy = dyBase + shift;
    if (kind === "GlyphRun") {
      if (!inBand(kind, body, opts, band)) continue;
      const glyphs = ir.display.glyphs.slice(
        body.glyphs.start,
        body.glyphs.start + body.glyphs.len,
      );
      const font = fonts[body.font] || fonts[0] || { family: "serif", weight: 400, style: 0 };
      const weight = body.weight || font.weight || 400;
      ctx.font = cssFont(font.family, weight, body.style ?? font.style, body.size);
      ctx.fillStyle = rgba(body.color);
      ctx.strokeStyle = rgba(body.color);
      ctx.textAlign = "left";
      ctx.textBaseline = "alphabetic";
      ctx.direction = "ltr";
      let chars = Array.from(body.text || "");
      if (body.dir === "Rtl") chars.reverse();
      let penX = body.origin.x + dx;
      const baseline = body.origin.y + dy;
      for (let i = 0; i < glyphs.length; i += 1) {
        const glyph = glyphs[i];
        const ch = chars[i];
        if (ch !== undefined) {
          const y = baseline + (glyph.dy || 0);
          ctx.fillText(ch, penX, y);
          if (opts.bold) {
            // 设置里的“粗体”不重排版：和旧位图路径一样只把笔画加粗。
            ctx.lineWidth = Math.max(0.35, body.size * 0.035);
            ctx.strokeText(ch, penX, y);
          }
        }
        penX += glyph.dx;
      }
      if (body.underline) {
        const width = penX - (body.origin.x + dx);
        if (width > 0) {
          const y = baseline + Math.max(body.size * 0.08, 1);
          const h = Math.max(body.size * 0.055, 1);
          ctx.fillRect(body.origin.x + dx, y, width, h);
        }
      }
    } else if (kind === "Rect") {
      const rect = body.rect;
      if (!inBand(kind, body, opts, band)) continue;
      ctx.fillStyle = rgba(body.color);
      ctx.fillRect(rect.x + dx, rect.y + dy, rect.w, rect.h);
    } else if (kind === "Border") {
      const rect = body.rect;
      if (!inBand(kind, body, opts, band)) continue;
      const width = body.width;
      ctx.fillStyle = rgba(body.color);
      const parts = [
        [rect.x, rect.y, rect.w, width.top],
        [rect.x, rect.y + rect.h - width.bottom, rect.w, width.bottom],
        [rect.x, rect.y, width.left, rect.h],
        [rect.x + rect.w - width.right, rect.y, width.right, rect.h],
      ];
      for (const [x, y, w, h] of parts) {
        if (w > 0 && h > 0) ctx.fillRect(x + dx, y + dy, w, h);
      }
    } else if (kind === "Image") {
      if (!inBand(kind, body, opts, band)) continue;
      drawImageOp(ctx, body, dx, dy, images);
    } else if (kind === "Unresolved") {
      const rect = body.rect;
      if (!inBand(kind, body, opts, band)) continue;
      ctx.strokeStyle = "#c8c4bc";
      ctx.lineWidth = 1;
      ctx.setLineDash([4, 4]);
      ctx.strokeRect(rect.x + dx, rect.y + dy, rect.w, rect.h);
      ctx.setLineDash([]);
    } else if (kind === "Clip") {
      const rect = body.rect;
      if (!inBand(kind, body, opts, band)) continue;
      ctx.save();
      ctx.beginPath();
      ctx.rect(rect.x + dx, rect.y + dy, rect.w, rect.h);
      ctx.clip();
      drawOps(ctx, ir, fonts, body.ops || [], opts, band, dx, dyBase, shift);
      ctx.restore();
    } else if (kind === "Link") {
      // 热区只给命中测试用，不直接画。
    }
  }
}

export function pageBox(ir, pageIndex) {
  const page = ir.pages[pageIndex];
  if (!page) return null;
  return {
    width: page.size.w + page.inset.left + page.inset.right,
    height: page.size.h + page.inset.top + page.inset.bottom,
  };
}

// 把一章的某一页画到 ctx。ctx 应该已经按 dpr 缩放、坐标是 CSS px。
export function drawPage(ctx, layout, pageIndex, opts = {}) {
  const ir = layout.ir;
  const page = ir && ir.pages && ir.pages[pageIndex];
  if (!page) return null;
  const box = pageBox(ir, pageIndex);
  ctx.fillStyle = opts.background || "#fff";
  ctx.fillRect(0, 0, box.width, box.height);
  const next = ir.pages[pageIndex + 1]
    ? ir.pages[pageIndex + 1].origin.y
    : page.origin.y + page.size.h;
  const band = [page.origin.y, next];
  const dx = page.inset.left;
  const dyBase = page.inset.top - page.origin.y;
  drawOps(
    ctx,
    ir,
    layout.fonts || [],
    ir.display.ops || [],
    { ...opts, pageIndex, images: opts.images },
    band,
    dx,
    dyBase,
    null,
  );
  return box;
}

// 连续流瓦片：把章内流坐标 [top, top+height) 画到 ctx（同样按 dpr 缩放好）。
export function drawFlowWindow(ctx, layout, top, height, opts = {}) {
  const ir = layout.ir;
  if (!ir || !ir.pages.length) return null;
  const page = ir.pages[0];
  const width =
    opts.width || page.size.w + page.inset.left + page.inset.right;
  ctx.fillStyle = opts.background || "#fff";
  ctx.fillRect(0, 0, width, height);
  const band = [top, top + height];
  const dx = page.inset.left;
  drawOps(
    ctx,
    ir,
    layout.fonts || [],
    ir.display.ops || [],
    { ...opts, pageIndex: null, images: opts.images },
    band,
    dx,
    -top,
    null,
  );
  return { width, height };
}

// 收集一章 IR 里引用到的图片 id；渲染前由宿主把字节取回来。
export function collectImageIds(ir) {
  const ids = new Set();
  const visit = (ops) => {
    for (const op of ops || []) {
      const kind = opKind(op);
      const body = op[kind];
      if (kind === "Image") ids.add(body.id);
      else if (kind === "Clip") visit(body.ops);
    }
  };
  if (ir && ir.display) visit(ir.display.ops);
  return [...ids];
}
