// 浏览器端字体度量：运行时用系统字体 / 已注册 FontFace 的 Canvas 测量结果
// 喂给 wasm layout，不再往引擎里注册字体字节，也不再做 Rust 光栅。
//
// 同一份 `browserFont` 在主线程和 Worker 里都能用：Worker 里走 OffscreenCanvas。

const STATS = {
  measureCalls: 0,
  shapeCalls: 0,
  chars: 0,
  pairs: 0,
  cacheHits: 0,
};

function stubContext() {
  const parsedSize = () => {
    const match = /(\\d+(?:\\.\\d+)?)px/.exec(ctx.font || "");
    return match ? Number(match[1]) : 16;
  };
  const ctx = {
    font: "16px sans-serif",
    measureText(text) {
      const size = parsedSize();
      return {
        width: Array.from(String(text)).length * size * 0.56,
        fontBoundingBoxAscent: size * 0.8,
        fontBoundingBoxDescent: size * 0.2,
      };
    },
  };
  return ctx;
}

function makeContext() {
  try {
    if (typeof document !== "undefined") {
      const canvas = document.createElement("canvas");
      canvas.width = 1;
      canvas.height = 1;
      const ctx = canvas.getContext("2d");
      if (ctx && typeof ctx.measureText === "function") {
        return ctx;
      }
    }
  } catch (error) {
    // 继续尝试 OffscreenCanvas / 兜底。
  }
  try {
    if (typeof OffscreenCanvas !== "undefined") {
      const ctx = new OffscreenCanvas(1, 1).getContext("2d");
      if (ctx && typeof ctx.measureText === "function") {
        return ctx;
      }
    }
  } catch (error) {
    // 无 Canvas 的环境（比如纯 JS 测试）退回等宽度占位。
  }
  return stubContext();
}

const ctx = makeContext();
const fontKeyCache = new Map();
const advanceCache = new Map();
const pairCache = new Map();
const metricsCache = new Map();

export function styleName(style) {
  if (style === 1 || style === "Italic" || style === "italic") {
    return "italic";
  }
  if (style === 2 || style === "Oblique" || style === "oblique") {
    return "oblique";
  }
  return "normal";
}

export function cssFont(family, weight, style, size) {
  return `${styleName(style)} ${weight} ${size}px ${family}`;
}

function fontKey(family, weight, style, size) {
  return `${family}\u0001${weight}\u0001${style}\u0001${size}`;
}

function setFont(family, weight, style, size) {
  ctx.font = cssFont(family, weight, style, size);
}

function advanceOf(ch, family, weight, style, size) {
  const key = `${fontKey(family, weight, style, size)}\u0002${ch}`;
  const hit = advanceCache.get(key);
  if (hit !== undefined) {
    STATS.cacheHits += 1;
    return hit;
  }
  setFont(family, weight, style, size);
  STATS.measureCalls += 1;
  const width = ctx.measureText(ch).width;
  const value = Number.isFinite(width) && width >= 0 ? width : 0;
  advanceCache.set(key, value);
  return value;
}

// CJK/全角字符之间实际不做 kerning；跳过 pair 探测，避免给运行时表塞无用项。
// 拉丁/标点的相邻 pair 用 measureText(a+b)-w(a)-w(b) 取 kerning。
function isWide(code) {
  return (
    (code >= 0x2e80 && code <= 0x303e) ||
    (code >= 0x3041 && code <= 0x33ff) ||
    (code >= 0x3400 && code <= 0x4dbf) ||
    (code >= 0x4e00 && code <= 0x9fff) ||
    (code >= 0xa000 && code <= 0xa4cf) ||
    (code >= 0xac00 && code <= 0xd7a3) ||
    (code >= 0xf900 && code <= 0xfaff) ||
    (code >= 0xfe30 && code <= 0xfe4f) ||
    (code >= 0xff00 && code <= 0xff60) ||
    (code >= 0xffe0 && code <= 0xffe6) ||
    (code >= 0x20000 && code <= 0x3fffd)
  );
}

function pairKern(a, b, family, weight, style, size) {
  const ca = a.codePointAt(0);
  const cb = b.codePointAt(0);
  if (ca < 0x20 || cb < 0x20) {
    return 0;
  }
  if (isWide(ca) && isWide(cb)) {
    return 0;
  }
  const key = `${fontKey(family, weight, style, size)}\u0003${a}\u0000${b}`;
  const hit = pairCache.get(key);
  if (hit !== undefined) {
    STATS.cacheHits += 1;
    return hit;
  }
  setFont(family, weight, style, size);
  STATS.measureCalls += 1;
  STATS.pairs += 1;
  const ab = ctx.measureText(a + b).width;
  const wa = advanceOf(a, family, weight, style, size);
  const wb = advanceOf(b, family, weight, style, size);
  let kern = ab - wa - wb;
  if (!Number.isFinite(kern) || Math.abs(kern) < 1e-4) {
    kern = 0;
  }
  pairCache.set(key, kern);
  return kern;
}

function shape(text, family, weight, style, size) {
  STATS.shapeCalls += 1;
  const chars = Array.from(text);
  STATS.chars += chars.length;
  const out = new Float32Array(chars.length);
  for (let i = 0; i < chars.length; i += 1) {
    out[i] = advanceOf(chars[i], family, weight, style, size);
  }
  for (let i = 0; i + 1 < chars.length; i += 1) {
    out[i] += pairKern(chars[i], chars[i + 1], family, weight, style, size);
  }
  return out;
}

function advance(text, family, weight, style, size) {
  return advanceOf(text, family, weight, style, size);
}

function metrics(family, weight, style, size) {
  const key = fontKey(family, weight, style, size);
  const hit = metricsCache.get(key);
  if (hit !== undefined) {
    return hit;
  }
  setFont(family, weight, style, size);
  STATS.measureCalls += 1;
  const measured = ctx.measureText("Ag永");
  const ascent =
    Number.isFinite(measured.fontBoundingBoxAscent) && measured.fontBoundingBoxAscent > 0
      ? measured.fontBoundingBoxAscent
      : size * 0.8;
  const descent =
    Number.isFinite(measured.fontBoundingBoxDescent) && measured.fontBoundingBoxDescent >= 0
      ? measured.fontBoundingBoxDescent
      : size * 0.2;
  const value = new Float32Array([ascent, descent]);
  metricsCache.set(key, value);
  return value;
}

function covers(text, family, weight, style, size) {
  return advanceOf(text, family, weight, style, size) > 0;
}

export function installBrowserFont() {
  globalThis.browserFont = { shape, advance, metrics, covers };
  return STATS;
}

export function stats() {
  return { ...STATS };
}
