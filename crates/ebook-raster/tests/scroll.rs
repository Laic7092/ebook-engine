//! 滚动帧复用的三块砖：`from_pixels` / `clear_rows` / `shift_rows`。
//!
//! 这三块加在一起的意思是「一整屏像素可以原地挪，不用第二块缓冲」。搬错了
//! 一行就是整屏错位，所以这里逐字节钉住。

use ebook_ir::Rgba8;
use ebook_raster::RgbaSurface;

fn tone(row: u32) -> Rgba8 {
    Rgba8::new(row as u8, (row * 3) as u8, (row * 7) as u8, 255)
}

/// 一屏 4 行 × 3 列，每行涂自己的行号。
fn screen() -> Vec<Rgba8> {
    (0..4).flat_map(|row| [tone(row); 3]).collect()
}

fn row_of(surface: &RgbaSurface, row: u32) -> Rgba8 {
    surface.pixel(0, row).expect("in bounds")
}

#[test]
fn shifting_up_moves_rows_and_leaves_the_rest() {
    let mut surface = RgbaSurface::from_pixels(3, 4, screen(), Rgba8::WHITE);
    // 往上滚一行：第 1..4 行 → 第 0..3 行。
    surface.shift_rows(1);
    assert_eq!(row_of(&surface, 0), tone(1));
    assert_eq!(row_of(&surface, 1), tone(2));
    assert_eq!(row_of(&surface, 2), tone(3));
    // 第 3 行是搬过来的旧内容，调用方负责按脏矩形重画；这里只看它没被改坏。
    assert_eq!(row_of(&surface, 3), tone(3));
}

#[test]
fn shifting_down_moves_rows_the_other_way() {
    let mut surface = RgbaSurface::from_pixels(3, 4, screen(), Rgba8::WHITE);
    // 往下滚一行：第 0..3 行 → 第 1..4 行。
    surface.shift_rows(-1);
    assert_eq!(row_of(&surface, 1), tone(0));
    assert_eq!(row_of(&surface, 2), tone(1));
    assert_eq!(row_of(&surface, 3), tone(2));
}

#[test]
fn a_shift_further_than_the_screen_does_nothing() {
    let mut surface = RgbaSurface::from_pixels(3, 4, screen(), Rgba8::WHITE);
    surface.shift_rows(4);
    assert_eq!(row_of(&surface, 0), tone(0));
    surface.shift_rows(-4);
    assert_eq!(row_of(&surface, 0), tone(0));
}

#[test]
fn clearing_a_band_leaves_the_other_rows_alone() {
    let mut surface = RgbaSurface::from_pixels(3, 4, screen(), Rgba8::WHITE);
    // 只重画第 1..3 行。
    surface.clear_rows(1, 3, Rgba8::WHITE);
    assert_eq!(row_of(&surface, 0), tone(0));
    assert_eq!(row_of(&surface, 1), Rgba8::WHITE);
    assert_eq!(row_of(&surface, 2), Rgba8::WHITE);
    assert_eq!(row_of(&surface, 3), tone(3));
    // 超出范围的带子不越界、不改像素。
    surface.clear_rows(2, 99, Rgba8::new(0, 0, 0, 0));
    assert_eq!(row_of(&surface, 0), tone(0));
}

#[test]
fn a_short_buffer_is_padded_not_trusted() {
    // 缓冲比尺寸短：补白，不读越界。
    let surface = RgbaSurface::from_pixels(3, 4, vec![tone(0); 6], Rgba8::WHITE);
    assert_eq!(row_of(&surface, 0), tone(0));
    assert_eq!(row_of(&surface, 3), Rgba8::WHITE);
    assert_eq!(surface.width(), 3);
    assert_eq!(surface.height(), 4);
}

#[test]
fn bytes_and_pixels_are_the_same_memory() {
    let surface = RgbaSurface::from_pixels(2, 2, screen()[..4].to_vec(), Rgba8::WHITE);
    let bytes = surface.as_bytes();
    assert_eq!(bytes.len(), 16);
    assert_eq!(&bytes[0..4], &[0, 0, 0, 255]);
    // 换回像素缓冲：形状与内容都不变。
    let pixels = surface.into_pixels();
    assert_eq!(pixels.len(), 4);
    assert_eq!(pixels[0], tone(0));
}
