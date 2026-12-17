//! 图片头解析与像素解码。
//!
//! 排版只需要**固有尺寸**，渲染只需要**像素**。格式层因此只做两件事：
//! [`image_size`] 从文件头读出宽高，[`decode_image`] 把 PNG / JPEG 解成 RGBA。
//! PNG 走包装的 `miniz_oxide`，JPEG 交给 `zune-jpeg`；两者都是纯 Rust、
//! `no_std` 可用，native 与 wasm 走同一条路径，像素逐字节一致。
//!
//! 已知范围：PNG 只支持 8 位、非隔行、颜色类型 0/2/3/4/6（灰度、RGB、调色板、
//! 灰度+alpha、RGBA）；JPEG 支持基线/渐进、灰度/RGB/CMYK。GIF / WebP 只给尺寸
//! 不给像素，SVG 只在文件前部读根标签的 `width`/`height`/`viewBox`，不做光栅化。

use alloc::vec::Vec;

use ebook_ir::{ImageData, SizeF};

/// 从文件头读取图片固有尺寸。支持 PNG / JPEG / GIF / WebP / SVG。
///
/// 截断或无法识别的输入返回 `None`，不 panic。尺寸为 0 也按无效处理。
pub fn image_size(bytes: &[u8]) -> Option<SizeF> {
    let size = png_size(bytes)
        .or_else(|| jpeg_size(bytes))
        .or_else(|| gif_size(bytes))
        .or_else(|| webp_size(bytes))
        .or_else(|| svg_size(bytes))?;
    if size.w <= 0.0 || size.h <= 0.0 || !size.w.is_finite() || !size.h.is_finite() {
        None
    } else {
        Some(size)
    }
}

/// 从文件头猜 MIME。找不到时返回 `None`，由宿主按 `Book::asset` 的声明兜底。
pub fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if svg_tag(bytes).is_some() {
        Some("image/svg+xml")
    } else {
        None
    }
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn le_u16(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn le_u24(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 3)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], 0]))
}

fn png_size(bytes: &[u8]) -> Option<SizeF> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    // 第一个 chunk 必须是 IHDR：长度(4) 类型(4) 宽(4) 高(4)。
    if bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    let w = be_u32(bytes, 16)?;
    let h = be_u32(bytes, 20)?;
    Some(SizeF::new(w as f32, h as f32))
}

/// JPEG：扫描到 SOFn（C0..CF，跳过 DHT/DAC/RSTn），读高/宽。
fn jpeg_size(bytes: &[u8]) -> Option<SizeF> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let mut marker = bytes[i + 1];
        // 允许 0xFF 填充字节。
        while marker == 0xFF && i + 2 < bytes.len() {
            i += 1;
            marker = bytes[i + 1];
        }
        i += 2;
        // 无长度的独立标记。
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            continue;
        }
        let len = be_u16(bytes, i)? as usize;
        if len < 2 {
            return None;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            // 精度(1) 高(2) 宽(2)
            let h = be_u16(bytes, i + 3)?;
            let w = be_u16(bytes, i + 5)?;
            if w == 0 || h == 0 {
                return None;
            }
            return Some(SizeF::new(w as f32, h as f32));
        }
        i = i.checked_add(len)?;
    }
    None
}

fn gif_size(bytes: &[u8]) -> Option<SizeF> {
    if bytes.len() < 10 || !bytes.starts_with(b"GIF8") {
        return None;
    }
    let w = le_u16(bytes, 6)?;
    let h = le_u16(bytes, 8)?;
    Some(SizeF::new(w as f32, h as f32))
}

fn webp_size(bytes: &[u8]) -> Option<SizeF> {
    if bytes.len() < 16 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let kind = bytes.get(12..16)?;
    let data = bytes.get(20..)?;
    match kind {
        b"VP8X" => {
            // flags(4) 画布宽-1(3) 画布高-1(3)
            let w = le_u24(data, 4)? + 1;
            let h = le_u24(data, 7)? + 1;
            Some(SizeF::new(w as f32, h as f32))
        }
        b"VP8L" => {
            // 0x2f + 14 位宽-1 + 14 位高-1（小端位流）
            if data.first().copied()? != 0x2f {
                return None;
            }
            let bits = le_u32(data, 1)?;
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some(SizeF::new(w as f32, h as f32))
        }
        b"VP8 " => {
            // 3 字节起始码 + 宽(2) 高(2)，宽高各 14 位有效。
            if data.get(3..6)? != [0x9d, 0x01, 0x2a] {
                return None;
            }
            let w = (le_u16(data, 6)? & 0x3FFF) as u32;
            let h = (le_u16(data, 8)? & 0x3FFF) as u32;
            Some(SizeF::new(w as f32, h as f32))
        }
        _ => None,
    }
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

// ---------------------------------------------------------------------------
// SVG 固有尺寸
// ---------------------------------------------------------------------------

/// 只扫描文件前部。SVG 的根标签通常就在开头，没必要为防御性解析读完整文件。
const SVG_SCAN_LIMIT: usize = 8 * 1024;

/// 找到根 `<svg>` 标签，返回 `<svg` 与结尾 `>` 之间的属性文本。
///
/// 跳过 BOM、前导空白、XML 声明、注释与 DOCTYPE；遇到别的根元素就放弃。
fn svg_tag(bytes: &[u8]) -> Option<&[u8]> {
    let bytes = &bytes[..bytes.len().min(SVG_SCAN_LIMIT)];
    let mut i = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    loop {
        i = skip_ascii_space(bytes, i);
        let rest = bytes.get(i..)?;
        if rest.starts_with(b"<?") {
            // XML 声明或其它处理指令。
            i = find_bytes(bytes, i + 2, b"?>")?.checked_add(2)?;
        } else if rest.starts_with(b"<!--") {
            i = find_bytes(bytes, i + 4, b"-->")?.checked_add(3)?;
        } else if starts_with_ignore_ascii_case(rest, b"<!DOCTYPE") {
            // DOCTYPE 可能带内部子集，`>` 不一定就是结尾。
            i = find_doctype_end(bytes, i + 9)?.checked_add(1)?;
        } else if rest.starts_with(b"<svg") {
            let boundary = *bytes.get(i + 4)?;
            if !boundary.is_ascii_whitespace() && boundary != b'>' && boundary != b'/' {
                return None;
            }
            let end = find_tag_end(bytes, i + 4)?;
            return bytes.get(i + 4..end);
        } else {
            return None;
        }
    }
}

fn skip_ascii_space(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

fn starts_with_ignore_ascii_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn find_bytes(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let mut i = from;
    while i.checked_add(needle.len())? <= bytes.len() {
        if bytes.get(i..i + needle.len())? == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// 找标签结尾的 `>`，引号内的 `>` 不算。
fn find_tag_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut quote = None;
    while let Some(&b) = bytes.get(i) {
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'\'' | b'"' => quote = Some(b),
                b'>' => return Some(i),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn find_doctype_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut quote = None;
    let mut depth = 0usize;
    while let Some(&b) = bytes.get(i) {
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'\'' | b'"' => quote = Some(b),
                b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b'>' if depth == 0 => return Some(i),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// 在属性文本里找某个属性值，属性顺序任意、名字大小写不敏感、单双引号都支持。
fn svg_attr<'a>(tag: &'a [u8], wanted: &[u8]) -> Option<&'a [u8]> {
    let mut i = 0;
    while i < tag.len() {
        while tag
            .get(i)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'/')
        {
            i += 1;
        }
        if i >= tag.len() {
            break;
        }
        let name_start = i;
        while tag
            .get(i)
            .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'=' && *b != b'/' && *b != b'>')
        {
            i += 1;
        }
        let name = tag.get(name_start..i)?;
        i = skip_ascii_space(tag, i);
        let value = if tag.get(i) == Some(&b'=') {
            i += 1;
            i = skip_ascii_space(tag, i);
            match tag.get(i).copied() {
                Some(q @ (b'\'' | b'"')) => {
                    i += 1;
                    let start = i;
                    while tag.get(i).is_some_and(|b| *b != q) {
                        i += 1;
                    }
                    let end = i;
                    i = i.checked_add(1)?;
                    Some(tag.get(start..end)?)
                }
                Some(_) => {
                    let start = i;
                    while tag
                        .get(i)
                        .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'>' && *b != b'/')
                    {
                        i += 1;
                    }
                    Some(tag.get(start..i)?)
                }
                None => None,
            }
        } else {
            None
        };
        if name.eq_ignore_ascii_case(wanted) {
            return value;
        }
        if i == name_start {
            // 兜底推进，避免空属性名让循环原地打转。
            i += 1;
        }
    }
    None
}

/// 解析 SVG 的绝对长度，按 CSS px 换算。百分比、负数和未知单位都算无效。
fn svg_length(value: &[u8]) -> Option<f32> {
    let text = core::str::from_utf8(value).ok()?.trim();
    let bytes = text.as_bytes();
    let mut i = 0;
    if matches!(bytes.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let mut digits = 0;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
        digits += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(bytes.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let exp_start = j;
        while bytes.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    let number = text.get(..i)?.parse::<f64>().ok()?;
    let unit = text.get(i..)?.trim();
    let scale = if unit.is_empty() || unit.eq_ignore_ascii_case("px") {
        1.0
    } else if unit.eq_ignore_ascii_case("pt") {
        4.0 / 3.0
    } else if unit.eq_ignore_ascii_case("pc") {
        16.0
    } else if unit.eq_ignore_ascii_case("in") {
        96.0
    } else if unit.eq_ignore_ascii_case("cm") {
        96.0 / 2.54
    } else if unit.eq_ignore_ascii_case("mm") {
        96.0 / 25.4
    } else {
        return None;
    };
    let px = number * scale;
    if !px.is_finite() || px <= 0.0 {
        return None;
    }
    Some(px as f32)
}

fn svg_viewbox(value: &[u8]) -> Option<SizeF> {
    let text = core::str::from_utf8(value).ok()?;
    let mut numbers = [0.0f64; 4];
    let mut count = 0usize;
    for token in text.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if token.is_empty() {
            continue;
        }
        if count == numbers.len() {
            return None;
        }
        numbers[count] = token.parse::<f64>().ok()?;
        count += 1;
    }
    if count != numbers.len() || !numbers.iter().all(|n| n.is_finite()) {
        return None;
    }
    let (w, h) = (numbers[2], numbers[3]);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some(SizeF::new(w as f32, h as f32))
}

fn svg_size(bytes: &[u8]) -> Option<SizeF> {
    let tag = svg_tag(bytes)?;
    let width = svg_attr(tag, b"width").and_then(svg_length);
    let height = svg_attr(tag, b"height").and_then(svg_length);
    let viewbox = svg_attr(tag, b"viewBox").and_then(svg_viewbox);
    let size = match (width, height) {
        (Some(w), Some(h)) => SizeF::new(w, h),
        // 只有一边有单位时，借用 viewBox 的宽高比补另一边。
        (Some(w), None) => {
            let vb = viewbox?;
            SizeF::new(w, w * vb.h / vb.w)
        }
        (None, Some(h)) => {
            let vb = viewbox?;
            SizeF::new(h * vb.w / vb.h, h)
        }
        (None, None) => viewbox?,
    };
    (size.w.is_finite() && size.h.is_finite()).then_some(size)
}

// ---------------------------------------------------------------------------
// PNG 解码
// ---------------------------------------------------------------------------

struct Header {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
    interlace: u8,
}

/// 单张图解码后的像素上限（约 80MB RGBA）。超过就返回 `None`，由宿主画
/// 占位，而不是把 wasm/移动端线性内存一次吃穿。
const MAX_DECODE_PIXELS: u64 = 20_000_000;

/// 把支持的格式解成 RGBA8；不认识的格式返回 `None`（宿主画占位）。
///
/// 分发只按魔数，不看扩展名或 MIME：书里声明的类型经常错，字节不会。
pub fn decode_image(bytes: &[u8]) -> Option<ImageData> {
    if let Some(size) = image_size(bytes) {
        let pixels = (size.w.max(0.0) as u64).saturating_mul(size.h.max(0.0) as u64);
        if pixels > MAX_DECODE_PIXELS {
            return None;
        }
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return decode_png(bytes);
    }
    #[cfg(feature = "jpeg")]
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return decode_jpeg(bytes);
    }
    None
}

/// 单边像素上限。JPEG 的 `ImageInfo` 是 `u16`，这里再兜一层，
/// 避免超大图把 wasm 线性内存一次吃完。
#[cfg(feature = "jpeg")]
const MAX_DECODE_SIDE: usize = 16_384;

/// 解码到足够页面使用的分辨率。
///
/// 阅读器把一张 4000×6000 的插图缩到 1000 px 宽来显示时，完整 RGBA 是
/// 96 MB，而页面实际只需要几 MB。这里先按原分辨率解码，再做一个确定性的
/// 面积平均降采样；缓存和后续双线性采样都只面对小图。
///
/// `max_w` / `max_h` 是设备像素。任一为 0 时返回原图。
pub fn decode_image_scaled(bytes: &[u8], max_w: u32, max_h: u32) -> Option<ImageData> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        // PNG 可以只按目标尺寸生成 RGBA：原始采样直接参与区域平均。
        return decode_png_scaled(bytes, max_w, max_h);
    }
    let image = decode_image(bytes)?;
    Some(downsample_image(&image, max_w, max_h))
}

/// 目标尺寸：保持宽高比、不放大。返回 `None` 表示原图已经够小。
fn scaled_dims(w: u32, h: u32, max_w: u32, max_h: u32) -> Option<(u32, u32)> {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 || (w <= max_w && h <= max_h) {
        return None;
    }
    // 选受限的那一边，另一边按原宽高比四舍五入。用交叉相乘比较，避免浮点。
    let (dw, dh) = if max_w as u64 * h as u64 <= max_h as u64 * w as u64 {
        let dw = max_w.max(1);
        let dh =
            ((h as u64 * dw as u64 + w as u64 / 2) / w as u64).clamp(1, max_h.max(1) as u64) as u32;
        (dw, dh)
    } else {
        let dh = max_h.max(1);
        let dw =
            ((w as u64 * dh as u64 + h as u64 / 2) / h as u64).clamp(1, max_w.max(1) as u64) as u32;
        (dw, dh)
    };
    (dw != w || dh != h).then_some((dw, dh))
}

/// 每个目标行覆盖的源行区间 `[y0, y1)`。相邻行可能重叠一行。
fn row_span(h: u32, dh: u32, y: u32) -> (u32, u32) {
    let y0 = (y as u64 * h as u64 / dh as u64) as u32;
    let y1 = (((y as u64 + 1) * h as u64).div_ceil(dh as u64)) as u32;
    let y0 = y0.min(h - 1);
    (y0, y1.max(y0 + 1).min(h))
}

/// 每个目标列覆盖的源列区间 `[x0, x1)`。
fn column_spans(w: u32, dw: u32) -> Vec<(u32, u32)> {
    (0..dw)
        .map(|x| {
            let x0 = (x as u64 * w as u64 / dw as u64) as u32;
            let x1 = (((x as u64 + 1) * w as u64).div_ceil(dw as u64)) as u32;
            (x0.min(w - 1), x1.max(x0 + 1).min(w))
        })
        .collect()
}

/// 面积平均降采样，保持宽高比，不放大。
///
/// 透明像素按 alpha 预乘后参与平均，避免透明边缘把颜色拉黑；输出仍是
/// straight RGBA。全部用整数运算，native 与 wasm 逐字节一致。
pub fn downsample_image(image: &ImageData, max_w: u32, max_h: u32) -> ImageData {
    let (w, h) = (image.w, image.h);
    let Some((dw, dh)) = scaled_dims(w, h, max_w, max_h) else {
        return image.clone();
    };
    let xs = column_spans(w, dw);

    let mut out = Vec::with_capacity(dw as usize * dh as usize * 4);
    for y in 0..dh {
        let (y0, y1) = row_span(h, dh, y);
        for &(x0, x1) in &xs {
            let mut acc_a = 0u64;
            let mut acc = [0u64; 3];
            let mut count = 0u64;
            for sy in y0..y1 {
                let row = sy as usize * w as usize * 4;
                for sx in x0..x1 {
                    let index = row + sx as usize * 4;
                    let a = image.rgba[index + 3] as u64;
                    acc_a += a;
                    acc[0] += image.rgba[index] as u64 * a;
                    acc[1] += image.rgba[index + 1] as u64 * a;
                    acc[2] += image.rgba[index + 2] as u64 * a;
                    count += 1;
                }
            }
            let alpha = ((acc_a + count / 2) / count) as u8;
            let denom = acc_a.max(1);
            let rgb = [
                ((acc[0] + acc_a / 2) / denom) as u8,
                ((acc[1] + acc_a / 2) / denom) as u8,
                ((acc[2] + acc_a / 2) / denom) as u8,
            ];
            if acc_a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
            }
        }
    }
    ImageData {
        w: dw,
        h: dh,
        rgba: out,
    }
}

#[cfg(feature = "jpeg")]
fn decode_jpeg(bytes: &[u8]) -> Option<ImageData> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let options = DecoderOptions::new_fast()
        .set_max_width(MAX_DECODE_SIDE)
        .set_max_height(MAX_DECODE_SIDE)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (w, h) = (info.width as u32, info.height as u32);
    if w == 0 || h == 0 {
        return None;
    }
    // 输出色空是我们自己要的 RGBA；只有灰度源（单通道）和 RGB 需要补齐。
    let space = decoder.output_colorspace()?;
    let rgba = match space {
        ColorSpace::RGBA => pixels,
        ColorSpace::RGB => expand(&pixels, 3, |px| [px[0], px[1], px[2], 255])?,
        ColorSpace::Luma => expand(&pixels, 1, |px| [px[0], px[0], px[0], 255])?,
        ColorSpace::LumaA => expand(&pixels, 2, |px| [px[0], px[0], px[0], px[1]])?,
        _ => return None,
    };
    let need = w as usize * h as usize * 4;
    if rgba.len() < need {
        return None;
    }
    let mut rgba = rgba;
    rgba.truncate(need);
    Some(ImageData { w, h, rgba })
}

#[cfg(feature = "jpeg")]
fn expand(bytes: &[u8], channels: usize, map: impl Fn(&[u8]) -> [u8; 4]) -> Option<Vec<u8>> {
    if !bytes.len().is_multiple_of(channels) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / channels * 4);
    for px in bytes.chunks_exact(channels) {
        out.extend_from_slice(&map(px));
    }
    Some(out)
}

/// 把 8 位、非隔行 PNG 解成 RGBA8。范围外的 PNG 返回 `None`。
/// PNG 里解码需要的分块。
struct PngParts<'a> {
    header: Header,
    /// IDAT 分块，直接借用输入字节，避免为整条压缩流再分配一份。
    idat: Vec<&'a [u8]>,
    palette: Vec<[u8; 3]>,
    alpha: Vec<u8>,
}

fn parse_png<'a>(bytes: &'a [u8]) -> Option<PngParts<'a>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut header: Option<Header> = None;
    let mut idat: Vec<&'a [u8]> = Vec::new();
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut alpha: Vec<u8> = Vec::new();
    let mut i = 8usize;
    while i + 8 <= bytes.len() {
        let len = be_u32(bytes, i)? as usize;
        let kind = bytes.get(i + 4..i + 8)?;
        let body = bytes.get(i + 8..i + 8 + len)?;
        match kind {
            b"IHDR" => {
                if body.len() < 13 {
                    return None;
                }
                header = Some(Header {
                    width: be_u32(body, 0)?,
                    height: be_u32(body, 4)?,
                    depth: body[8],
                    color: body[9],
                    interlace: body[12],
                });
            }
            b"PLTE" => {
                for chunk in body.chunks(3).take_while(|chunk| chunk.len() == 3) {
                    palette.push([chunk[0], chunk[1], chunk[2]]);
                }
            }
            b"tRNS" => alpha = body.to_vec(),
            b"IDAT" => idat.push(body),
            b"IEND" => break,
            _ => {}
        }
        i = i.checked_add(12 + len)?;
    }
    let header = header?;
    if header.depth != 8 || header.interlace != 0 {
        return None;
    }
    if header.width == 0 || header.height == 0 {
        return None;
    }
    if header.width > 16384 || header.height > 16384 {
        return None;
    }
    Some(PngParts {
        header,
        idat,
        palette,
        alpha,
    })
}

fn png_channels(parts: &PngParts) -> Option<usize> {
    match parts.header.color {
        0 | 3 => Some(1),
        2 => Some(3),
        4 => Some(2),
        6 => Some(4),
        _ => None,
    }
}

/// 逐行解压 + 反滤波的 PNG 扫描线流。
///
/// IDAT 按 16 KB 块流式解压，只保留“上一行 / 当前行”和一小段还没凑满一行的
/// 数据，不再需要整张图的未压缩缓冲（6 MP RGB 约 18 MB）。
struct PngRows<'a> {
    state: miniz_oxide::inflate::stream::InflateState,
    input: &'a [&'a [u8]],
    segment: usize,
    in_pos: usize,
    buf: Vec<u8>,
    start: usize,
    stride: usize,
    bpp: usize,
    prev: Vec<u8>,
    cur: Vec<u8>,
    chunk: Vec<u8>,
    ended: bool,
    failed: bool,
}

impl<'a> PngRows<'a> {
    fn new(input: &'a [&'a [u8]], stride: usize, bpp: usize) -> Self {
        Self {
            state: miniz_oxide::inflate::stream::InflateState::new(miniz_oxide::DataFormat::Zlib),
            input,
            segment: 0,
            in_pos: 0,
            buf: Vec::new(),
            start: 0,
            stride,
            bpp,
            prev: alloc::vec![0u8; stride],
            cur: alloc::vec![0u8; stride],
            chunk: alloc::vec![0u8; 16 * 1024],
            ended: false,
            failed: false,
        }
    }

    /// 解压一小块，返回这次是否还有进展。
    fn pump(&mut self) -> bool {
        if self.failed || self.ended {
            return false;
        }
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        } else if self.start >= 16 * 1024 {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        let done = self.segment >= self.input.len();
        let flush = if done {
            miniz_oxide::MZFlush::Finish
        } else {
            miniz_oxide::MZFlush::None
        };
        let input = self
            .input
            .get(self.segment)
            .map_or(&[][..], |seg| &seg[self.in_pos.min(seg.len())..]);
        let result =
            miniz_oxide::inflate::stream::inflate(&mut self.state, input, &mut self.chunk, flush);
        self.in_pos += result.bytes_consumed;
        if let Some(seg) = self.input.get(self.segment) {
            if self.in_pos >= seg.len() {
                self.segment += 1;
                self.in_pos = 0;
            }
        }
        self.buf
            .extend_from_slice(&self.chunk[..result.bytes_written]);
        match result.status {
            Ok(miniz_oxide::MZStatus::StreamEnd) => self.ended = true,
            Ok(_) => {}
            Err(_) => {
                self.failed = true;
                self.ended = true;
            }
        }
        result.bytes_consumed > 0 || result.bytes_written > 0
    }

    /// 下一行反滤波后的采样（不含开头的 filter 字节）。截断或损坏返回 `None`。
    fn next_row(&mut self) -> Option<&[u8]> {
        loop {
            if self.buf.len() - self.start > self.stride {
                break;
            }
            if !self.pump() {
                return None;
            }
        }
        let Self {
            buf,
            start,
            stride,
            bpp,
            prev,
            cur,
            ..
        } = self;
        let filter = buf[*start];
        let line = &buf[*start + 1..*start + 1 + *stride];
        unfilter_row(filter, line, prev, cur, *bpp);
        *start += *stride + 1;
        core::mem::swap(prev, cur);
        Some(&prev[..*stride])
    }
}

fn unfilter_row(filter: u8, line: &[u8], prev: &[u8], cur: &mut [u8], bpp: usize) {
    let stride = cur.len();
    match filter {
        0 => cur.copy_from_slice(line),
        1 => {
            let first = bpp.min(stride);
            cur[..first].copy_from_slice(&line[..first]);
            for x in first..stride {
                cur[x] = line[x].wrapping_add(cur[x - bpp]);
            }
        }
        2 => {
            for (value, (raw, up)) in cur.iter_mut().zip(line.iter().zip(prev)) {
                *value = raw.wrapping_add(*up);
            }
        }
        3 => {
            let first = bpp.min(stride);
            for x in 0..first {
                cur[x] = line[x].wrapping_add((prev[x] as u16 / 2) as u8);
            }
            for x in first..stride {
                let avg = (cur[x - bpp] as u16 + prev[x] as u16) / 2;
                cur[x] = line[x].wrapping_add(avg as u8);
            }
        }
        4 => {
            let first = bpp.min(stride);
            for x in 0..first {
                cur[x] = line[x].wrapping_add(paeth(0, prev[x], 0));
            }
            for x in first..stride {
                let value = paeth(cur[x - bpp], prev[x], prev[x - bpp]);
                cur[x] = line[x].wrapping_add(value);
            }
        }
        _ => cur.copy_from_slice(line),
    }
}

/// 一行原始采样展开成 straight RGBA，写进等长的目标行。
fn expand_row(color: u8, palette: &[[u8; 3]], alpha: &[u8], line: &[u8], dst: &mut [u8]) {
    match color {
        0 => {
            for (out, &g) in dst.as_chunks_mut::<4>().0.iter_mut().zip(line) {
                out[0] = g;
                out[1] = g;
                out[2] = g;
                out[3] = 255;
            }
        }
        2 => {
            for (out, px) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(line.as_chunks::<3>().0)
            {
                out[0] = px[0];
                out[1] = px[1];
                out[2] = px[2];
                out[3] = 255;
            }
        }
        3 => {
            for (out, &entry) in dst.as_chunks_mut::<4>().0.iter_mut().zip(line) {
                let entry = entry as usize;
                let rgb = palette.get(entry).copied().unwrap_or([0, 0, 0]);
                out[0] = rgb[0];
                out[1] = rgb[1];
                out[2] = rgb[2];
                out[3] = alpha.get(entry).copied().unwrap_or(255);
            }
        }
        4 => {
            for (out, px) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(line.as_chunks::<2>().0)
            {
                out[0] = px[0];
                out[1] = px[0];
                out[2] = px[0];
                out[3] = px[1];
            }
        }
        _ => dst.copy_from_slice(line),
    }
}

/// 把 8 位、非隔行 PNG 解成 RGBA8。范围外的 PNG 返回 `None`。
pub fn decode_png(bytes: &[u8]) -> Option<ImageData> {
    let parts = parse_png(bytes)?;
    let channels = png_channels(&parts)?;
    let (w, h) = (parts.header.width, parts.header.height);
    if w as u64 * h as u64 > MAX_DECODE_PIXELS {
        return None;
    }
    let width = w as usize;
    let height = h as usize;
    let mut rgba = alloc::vec![0u8; width * height * 4];
    let mut rows = PngRows::new(&parts.idat, width * channels, channels);
    for y in 0..height {
        let line = rows.next_row()?;
        expand_row(
            parts.header.color,
            &parts.palette,
            &parts.alpha,
            line,
            &mut rgba[y * width * 4..(y + 1) * width * 4],
        );
    }
    Some(ImageData { w, h, rgba })
}

/// 按目标行累加的 RGBA 区域平均（alpha 预乘）。
struct AreaAcc {
    /// 每列 `[r, g, b, a]` 的预乘和。
    sums: Vec<u64>,
    /// 每列参与平均的像素数。
    counts: Vec<u64>,
}

impl AreaAcc {
    fn new(width: usize) -> Self {
        Self {
            sums: alloc::vec![0u64; width * 4],
            counts: alloc::vec![0u64; width],
        }
    }

    fn clear(&mut self) {
        self.sums.fill(0);
        self.counts.fill(0);
    }
}

fn row_pixel(line: &[u8], index: usize, color: u8, palette: &[[u8; 3]], alpha: &[u8]) -> [u8; 4] {
    match color {
        0 => {
            let g = line[index];
            [g, g, g, 255]
        }
        2 => {
            let at = index * 3;
            [line[at], line[at + 1], line[at + 2], 255]
        }
        3 => {
            let entry = line[index] as usize;
            let rgb = palette.get(entry).copied().unwrap_or([0, 0, 0]);
            [
                rgb[0],
                rgb[1],
                rgb[2],
                alpha.get(entry).copied().unwrap_or(255),
            ]
        }
        4 => {
            let at = index * 2;
            [line[at], line[at], line[at], line[at + 1]]
        }
        _ => {
            let at = index * 4;
            [line[at], line[at + 1], line[at + 2], line[at + 3]]
        }
    }
}

fn add_area_row(
    acc: &mut AreaAcc,
    line: &[u8],
    xs: &[(u32, u32)],
    color: u8,
    palette: &[[u8; 3]],
    alpha: &[u8],
) {
    for (column, &(x0, x1)) in xs.iter().enumerate() {
        let mut a = 0u64;
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        for sx in x0..x1 {
            let [pr, pg, pb, pa] = row_pixel(line, sx as usize, color, palette, alpha);
            let pa = pa as u64;
            a += pa;
            r += pr as u64 * pa;
            g += pg as u64 * pa;
            b += pb as u64 * pa;
        }
        let base = column * 4;
        acc.sums[base] += r;
        acc.sums[base + 1] += g;
        acc.sums[base + 2] += b;
        acc.sums[base + 3] += a;
        acc.counts[column] += (x1 - x0) as u64;
    }
}

/// 把一列累加结果写进输出。舍入与 [`downsample_image`] 一致。
fn emit_area_row(out: &mut Vec<u8>, acc: &mut AreaAcc) {
    for (column, &count) in acc.counts.iter().enumerate() {
        let base = column * 4;
        let alpha = acc.sums[base + 3];
        // 全透明块没有可用的颜色除法，直接输出透明像素。
        match alpha.checked_div(alpha) {
            Some(_) => out.extend_from_slice(&[
                ((acc.sums[base] + alpha / 2) / alpha) as u8,
                ((acc.sums[base + 1] + alpha / 2) / alpha) as u8,
                ((acc.sums[base + 2] + alpha / 2) / alpha) as u8,
                ((alpha + count / 2) / count) as u8,
            ]),
            None => out.extend_from_slice(&[0, 0, 0, 0]),
        }
    }
    acc.clear();
}

/// PNG 的“按目标尺寸解码”：流式解压 + 逐行区域平均，直接只在目标尺寸上
/// 分配 RGBA。结果与 [`downsample_image`] 逐字节一致。
fn decode_png_scaled(bytes: &[u8], max_w: u32, max_h: u32) -> Option<ImageData> {
    let parts = parse_png(bytes)?;
    let channels = png_channels(&parts)?;
    let (w, h) = (parts.header.width, parts.header.height);
    if w as u64 * h as u64 > MAX_DECODE_PIXELS {
        return None;
    }
    let Some((dw, dh)) = scaled_dims(w, h, max_w, max_h) else {
        return decode_png(bytes);
    };
    let xs = column_spans(w, dw);
    let ys: Vec<(u32, u32)> = (0..dh).map(|y| row_span(h, dh, y)).collect();
    let mut acc = AreaAcc::new(dw as usize);
    let mut out = Vec::with_capacity(dw as usize * dh as usize * 4);
    let mut rows = PngRows::new(&parts.idat, w as usize * channels, channels);
    let mut ty = 0usize;
    let mut sy = 0u32;
    while let Some(line) = rows.next_row() {
        while ty < dh as usize && ys[ty].1 <= sy {
            emit_area_row(&mut out, &mut acc);
            ty += 1;
        }
        let mut emitted = false;
        if ty < dh as usize && ys[ty].0 <= sy && sy < ys[ty].1 {
            add_area_row(
                &mut acc,
                line,
                &xs,
                parts.header.color,
                &parts.palette,
                &parts.alpha,
            );
            if sy + 1 == ys[ty].1 {
                emit_area_row(&mut out, &mut acc);
                ty += 1;
                emitted = true;
            }
        }
        // 相邻目标行的区间可能重叠一行：刚结束的下一行如果也覆盖这一行，
        // 同一份采样还要算进去。
        if emitted && ty < dh as usize && ys[ty].0 <= sy && sy < ys[ty].1 {
            add_area_row(
                &mut acc,
                line,
                &xs,
                parts.header.color,
                &parts.palette,
                &parts.alpha,
            );
        }
        sy += 1;
    }
    if sy != h {
        return None;
    }
    while ty < dh as usize {
        emit_area_row(&mut out, &mut acc);
        ty += 1;
    }
    Some(ImageData {
        w: dw,
        h: dh,
        rgba: out,
    })
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let pa = (p - a as i16).abs();
    let pb = (p - b as i16).abs();
    let pc = (p - c as i16).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}
