//! 图片头解析：PNG / JPEG / GIF / WebP / SVG 与截断输入。

use ebook_format::image::{
    decode_image, decode_image_scaled, decode_png, downsample_image, image_mime, image_size,
};

#[test]
fn png_ihdr_gives_the_size() {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&320u32.to_be_bytes());
    png.extend_from_slice(&200u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]);
    let size = image_size(&png).expect("png");
    assert_eq!((size.w, size.h), (320.0, 200.0));
    assert_eq!(image_mime(&png), Some("image/png"));
}

#[test]
fn jpeg_sof_gives_the_size() {
    // SOI, APP0（长度 16 的占位段）, SOF0（精度 8, 高 48, 宽 64）。
    let mut jpeg = vec![0xFF, 0xD8];
    jpeg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
    jpeg.extend_from_slice(&[0u8; 14]);
    jpeg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    jpeg.extend_from_slice(&48u16.to_be_bytes());
    jpeg.extend_from_slice(&64u16.to_be_bytes());
    jpeg.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    let size = image_size(&jpeg).expect("jpeg");
    assert_eq!((size.w, size.h), (64.0, 48.0));
    assert_eq!(image_mime(&jpeg), Some("image/jpeg"));
}

#[test]
fn gif_logical_screen_gives_the_size() {
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&31u16.to_le_bytes());
    gif.extend_from_slice(&17u16.to_le_bytes());
    gif.extend_from_slice(&[0, 0, 0]);
    let size = image_size(&gif).expect("gif");
    assert_eq!((size.w, size.h), (31.0, 17.0));
    assert_eq!(image_mime(&gif), Some("image/gif"));
}

#[test]
fn webp_vp8x_and_vp8l_give_the_size() {
    let mut vp8x = b"RIFF".to_vec();
    vp8x.extend_from_slice(&0u32.to_le_bytes());
    vp8x.extend_from_slice(b"WEBPVP8X");
    vp8x.extend_from_slice(&10u32.to_le_bytes()); // chunk size
    vp8x.extend_from_slice(&0u32.to_le_bytes()); // flags
    vp8x.extend_from_slice(&[0x3F, 0x00, 0x00]); // 画布宽 - 1 = 63
    vp8x.extend_from_slice(&[0x1F, 0x00, 0x00]); // 画布高 - 1 = 31
    let size = image_size(&vp8x).expect("vp8x");
    assert_eq!((size.w, size.h), (64.0, 32.0));

    let mut vp8l = b"RIFF".to_vec();
    vp8l.extend_from_slice(&0u32.to_le_bytes());
    vp8l.extend_from_slice(b"WEBPVP8L");
    vp8l.extend_from_slice(&5u32.to_le_bytes()); // chunk size
    vp8l.push(0x2F);
    // 宽 - 1 = 9，高 - 1 = 4，打包进 32 位小端。
    let bits: u32 = 9 | (4 << 14);
    vp8l.extend_from_slice(&bits.to_le_bytes());
    let size = image_size(&vp8l).expect("vp8l");
    assert_eq!((size.w, size.h), (10.0, 5.0));
    assert_eq!(image_mime(&vp8l), Some("image/webp"));
}

#[test]
fn svg_width_height_and_mime() {
    let svg = br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="120" height="90"></svg>"#;
    let size = image_size(svg).expect("svg");
    assert_eq!((size.w, size.h), (120.0, 90.0));
    assert_eq!(image_mime(svg), Some("image/svg+xml"));
}

#[test]
fn svg_length_units_are_css_pixels() {
    let svg = br#"<svg width="1in" height="2.54cm"/>"#;
    let size = image_size(svg).expect("svg units");
    assert!((size.w - 96.0).abs() < 0.001);
    assert!((size.h - 96.0).abs() < 0.001);

    let svg = br#"<svg width="72pt" height="6pc"/>"#;
    let size = image_size(svg).expect("svg pt/pc");
    assert!((size.w - 96.0).abs() < 0.001);
    assert!((size.h - 96.0).abs() < 0.001);

    let svg = br#"<svg width="25.4mm" height="25.4mm"/>"#;
    let size = image_size(svg).expect("svg mm");
    assert!((size.w - 96.0).abs() < 0.001);
    assert!((size.h - 96.0).abs() < 0.001);
}

#[test]
fn svg_percentages_fall_back_to_viewbox() {
    let svg = br#"<svg width="100%" height="100%" viewBox="0 0 300 200"/>"#;
    let size = image_size(svg).expect("svg viewBox");
    assert_eq!((size.w, size.h), (300.0, 200.0));
}

#[test]
fn svg_only_viewbox_gives_the_size() {
    let svg = br#"<svg viewBox="0 0 300 200"></svg>"#;
    let size = image_size(svg).expect("svg viewBox only");
    assert_eq!((size.w, size.h), (300.0, 200.0));
}

#[test]
fn svg_one_dimension_uses_viewbox_aspect_ratio() {
    let svg = br#"<svg width="200" viewBox="0 0 300 200"/>"#;
    let size = image_size(svg).expect("svg width only");
    assert_eq!(size.w, 200.0);
    assert!((size.h - 400.0 / 3.0).abs() < 0.001);

    let svg = br#"<svg height="200" viewBox="0 0 300 200"/>"#;
    let size = image_size(svg).expect("svg height only");
    assert_eq!(size.h, 200.0);
    assert!((size.w - 300.0).abs() < 0.001);
}

#[test]
fn svg_skips_bom_prolog_comments_and_doctype() {
    let svg = b"\xEF\xBB\xBF \n<?xml version=\"1.0\"?>\n<!-- cover -->\n<!DOCTYPE svg [ <!ENTITY x \"y\"> ]>\n<svg VIEWBOX='0 0 40 20' WIDTH=\"80\"></svg>";
    let size = image_size(svg).expect("svg prolog");
    assert_eq!(size.w, 80.0);
    assert!((size.h - 40.0).abs() < 0.001);
    assert_eq!(image_mime(svg), Some("image/svg+xml"));
}

#[test]
fn broken_svg_is_none_not_panic() {
    assert_eq!(image_size(b"<svg width=\"abc\" height=\"90\"/>"), None);
    assert_eq!(image_size(b"<svg viewBox=\"0 0 0 0\"/>"), None);
    assert_eq!(image_size(b"<svg width=\"-5\" height=\"10\"/>"), None);
    assert_eq!(image_size(b"<svg width=\"100\"/>"), None);
    assert_eq!(image_size(b"<svg width=\"100\" height=\"90\""), None);
    assert_eq!(image_size(b"<svg viewBox=\"0 0 10\"/>"), None);
    assert_eq!(image_size(b"<svg"), None);
    assert_eq!(image_size(b"<svg "), None);
}

#[test]
fn truncated_headers_are_none_not_panics() {
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
    assert_eq!(image_size(png), None);
    assert_eq!(image_size(&[0xFF, 0xD8, 0xFF]), None);
    assert_eq!(image_size(b"GIF89a\x01"), None);
    assert_eq!(image_size(b"RIFF\x00\x00\x00\x00WEBPVP8 "), None);
    assert_eq!(image_size(b""), None);
    assert_eq!(image_size(b"not an image"), None);
    // PNG 头里宽高为 0 也按无效处理。
    let mut zero = b"\x89PNG\r\n\x1a\n".to_vec();
    zero.extend_from_slice(&13u32.to_be_bytes());
    zero.extend_from_slice(b"IHDR");
    zero.extend_from_slice(&[0; 13]);
    assert_eq!(image_size(&zero), None);
}

#[test]
fn decoder_returns_pixels_for_the_fixture_png() {
    // fixtures/images.epub 里的 wide.png 是 12x6：左半红、右半蓝。
    let raw = fixture_epub();
    let reader = ebook_format::epub::EpubReader::open(&raw).expect("open");
    let (bytes, mime) = reader.asset("OEBPS/pics/wide.png").expect("wide.png");
    assert_eq!(mime, "image/png");
    let image = decode_png(bytes).expect("png decodes");
    assert_eq!((image.w, image.h), (12, 6));
    assert_eq!(&image.rgba[0..4], &[220, 40, 40, 255]);
    let last = image.rgba.len() - 4;
    assert_eq!(&image.rgba[last..], &[40, 60, 220, 255]);
}

#[test]
fn decoder_rejects_non_png_and_truncated_data() {
    assert!(decode_png(b"GIF89a").is_none());
    let raw = fixture_epub();
    let reader = ebook_format::epub::EpubReader::open(&raw).expect("open");
    let (bytes, _) = reader.asset("OEBPS/pics/wide.png").expect("wide.png");
    assert!(decode_png(&bytes[..bytes.len() / 2]).is_none());
}

fn fixture_epub() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/images.epub"
    ))
    .expect("fixtures/images.epub")
}

/// JPEG 走 `zune-jpeg`。真图来自 Go 标准库的测试图（4:2:0 色度抽样），
/// 夹具说明见 `fixtures/media/README.md`。
#[test]
fn jpeg_decodes_to_rgba() {
    let bytes = include_bytes!("../../../fixtures/media/go-video-001-q50-420.jpg");
    let size = image_size(bytes).expect("jpeg size");
    let image = decode_image(bytes).expect("jpeg decode");
    assert_eq!((image.w as f32, image.h as f32), (size.w, size.h));
    assert_eq!(image.rgba.len(), image.w as usize * image.h as usize * 4);
    assert!(
        image.rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255),
        "JPEG 没有 alpha 通道，补齐成不透明"
    );
}

/// 不认识的格式给 `None`，不 panic：渲染层据此画占位。
#[test]
fn unknown_image_bytes_are_not_decoded() {
    assert!(decode_image(b"GIF89a").is_none());
    assert!(decode_image(b"RIFF....WEBPVP8 ").is_none());
    assert!(decode_image(&[0xff, 0xd8, 0xff]).is_none());
}

#[test]
fn downsample_averages_blocks_and_preserves_aspect() {
    let raw = fixture_epub();
    let reader = ebook_format::epub::EpubReader::open(&raw).expect("open");
    let (bytes, _) = reader.asset("OEBPS/pics/wide.png").expect("wide.png");
    let full = decode_png(bytes).expect("png");
    let half = downsample_image(&full, 6, 3);
    assert_eq!((half.w, half.h), (6, 3));
    // 12x6 的左半红、右半蓝；缩到 6x3 后每列仍是纯色。
    assert_eq!(&half.rgba[0..4], &[220, 40, 40, 255]);
    let last = half.rgba.len() - 4;
    assert_eq!(&half.rgba[last..], &[40, 60, 220, 255]);
}

/// 现造一张 PNG：`scanlines` 里每行开头已经带 filter 字节。
fn build_png(w: u32, h: u32, color_type: u8, scanlines: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let mut crc_input = kind.to_vec();
        crc_input.extend_from_slice(body);
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, color_type, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    if color_type == 3 {
        chunk(&mut out, b"PLTE", &[10, 20, 30, 200, 150, 100, 0, 255, 0]);
        chunk(&mut out, b"tRNS", &[128]);
    }
    let idat = miniz_oxide::deflate::compress_to_vec_zlib(scanlines, 6);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// `decode_image_scaled` 对 PNG 走“按目标尺寸”路径，结果必须和
/// “完整解码 + 面积降采样”逐字节一致。
#[test]
fn scaled_png_matches_decode_then_downsample() {
    let (w, h) = (37u32, 23u32);
    let targets = [(10, 7), (20, 10), (5, 3), (80, 60), (37, 23)];
    for color_type in [2u8, 6] {
        let channels = if color_type == 6 { 4 } else { 3 };
        let mut scanlines = Vec::new();
        for y in 0..h {
            scanlines.push(0u8);
            for x in 0..w {
                let at = (x * 7) as u8;
                let base = (y * 11) as u8;
                scanlines.extend_from_slice(&[at, base, at ^ base]);
                if channels == 4 {
                    scanlines.push(if (x + y) % 3 == 0 { 128 } else { 255 });
                }
            }
        }
        let png = build_png(w, h, color_type, &scanlines);
        let full = decode_png(&png).expect("png");
        for (max_w, max_h) in targets {
            let scaled = decode_image_scaled(&png, max_w, max_h).expect("scaled");
            let expected = downsample_image(&full, max_w, max_h);
            assert_eq!((scaled.w, scaled.h), (expected.w, expected.h), "dims");
            assert_eq!(scaled.rgba, expected.rgba, "pixels {max_w}x{max_h}");
        }
    }
}

/// 调色板 + tRNS：目标尺寸路径也要和 RGBA 路径逐字节一致。
#[test]
fn scaled_palette_png_matches_decode_then_downsample() {
    let (w, h) = (19u32, 13u32);
    let mut scanlines = Vec::new();
    for y in 0..h {
        scanlines.push(0u8);
        for x in 0..w {
            scanlines.push(((x + y) % 3) as u8);
        }
    }
    let png = build_png(w, h, 3, &scanlines);
    let full = decode_png(&png).expect("png");
    for (max_w, max_h) in [(4, 3), (9, 6), (19, 13)] {
        let scaled = decode_image_scaled(&png, max_w, max_h).expect("scaled");
        let expected = downsample_image(&full, max_w, max_h);
        assert_eq!(scaled.rgba, expected.rgba, "pixels {max_w}x{max_h}");
    }
}

#[test]
fn downsample_does_not_upscale() {
    let image = ebook_ir::ImageData {
        w: 2,
        h: 1,
        rgba: vec![1, 2, 3, 255, 4, 5, 6, 255],
    };
    let same = downsample_image(&image, 100, 100);
    assert_eq!((same.w, same.h), (2, 1));
    assert_eq!(same.rgba, image.rgba);
}

#[test]
fn downsample_averages_in_premultiplied_alpha() {
    let image = ebook_ir::ImageData {
        w: 2,
        h: 1,
        rgba: vec![255, 0, 0, 0, 0, 0, 255, 255],
    };
    let one = downsample_image(&image, 1, 1);
    assert_eq!((one.w, one.h), (1, 1));
    // 透明红不参与平均，结果是半透明纯蓝，而不是把背景拉成紫色。
    assert_eq!(&one.rgba, &[0, 0, 255, 128]);
}

#[test]
fn scaled_decode_uses_the_same_pixels_as_two_steps() {
    let raw = fixture_epub();
    let reader = ebook_format::epub::EpubReader::open(&raw).expect("open");
    let (bytes, _) = reader.asset("OEBPS/pics/tall.png").expect("tall.png");
    let full = decode_image(bytes).expect("full");
    let scaled = decode_image_scaled(bytes, 2, 5).expect("scaled");
    assert_eq!((scaled.w, scaled.h), (2, 5));
    assert_eq!(scaled.rgba, downsample_image(&full, 2, 5).rgba);
}
