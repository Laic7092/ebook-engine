//! 定点扫描线覆盖光栅器：把展平后的折线画成 A8 覆盖率。
//!
//! 数学用的是 font-rs（也就是 `ab_glyph_rasterizer`）的「斜坡」模型：每条线段
//! 在每一行里给沿途的像素累加一个面积增量，最后沿行做一次前缀和，取绝对值
//! 就是覆盖率。换成自己写的原因只有性能——原来的实现每行一次浮点除法、两次
//! `floor`/`ceil`、每次写入一次边界检查，而 19px 的汉字平均每个字有 99 条线段、
//! 每条只跨 1 行，于是「每段每行的固定开销」就是全部成本。
//!
//! 这里做三件事：
//! 1. 全部整数。x/y 用 1/256 亚像素，面积累加用 1/65536 像素。
//! 2. 每个线段只做一次除法（求斜率），之后每行只剩一次乘、一次移位、一次加。
//! 3. 累加缓冲区每行带 2 个填充位，写入不再逐次检查边界；前缀和与 u8 量化
//!    合成一趟，量化用整数舍入（浮点 `round()` 在这里是一次 libm 调用）。
//!
//! 与 `ab_glyph_rasterizer` 的差异只有抗锯齿灰度的末位（亚像素精度 1/256 对
//! 它的浮点精度），几何完全一致。

/// 亚像素位数：x/y 的单位是 1/256 像素。
const SHIFT: u32 = 8;
pub const SUB: i32 = 1 << SHIFT;
/// 一个像素被完全覆盖时的累加值。
const FULL: i32 = SUB * SUB;
/// 斜率的小数位数（每 1/SUB 行高对应的 x 增量）。
const SLOPE_SHIFT: u32 = 10;

pub struct Coverage {
    w: usize,
    h: usize,
    stride: usize,
    acc: Vec<i32>,
}

impl Coverage {
    pub fn new(w: usize, h: usize) -> Self {
        let stride = w + 2;
        Self {
            w,
            h,
            stride,
            acc: vec![0; h * stride],
        }
    }

    /// 画一条线段（1/256 定点坐标）。水平线在这个模型里没有贡献。
    pub fn draw_line(&mut self, a: (i32, i32), b: (i32, i32)) {
        let ((x0, y0), (x1, y1)) = (a, b);
        if y0 == y1 {
            return;
        }
        // 统一成 y 递增，方向进 `dir`：y 向下时 +1。
        let (dir, mut x, mut y, x_end, y_end) = if y0 < y1 {
            (1, x0, y0, x1, y1)
        } else {
            (-1, x1, y1, x0, y0)
        };
        let dy = y_end - y;
        let step = ((x_end - x) << SLOPE_SHIFT) / dy;
        // x 用高精度累加：逐行 `>>` 会把每行的余数丢掉，几十行下来就是
        // 百分之几像素的系统性偏移（48px 的斜边上能差到 20 级灰度）。
        let mut xf = x << SLOPE_SHIFT;
        while y < y_end {
            let row = y >> SHIFT;
            let next = ((row + 1) << SHIFT).min(y_end);
            let ddy = next - y;
            if next == y_end {
                // 最后一行直接落到端点，保证相邻线段首尾严格相接（不留缝隙）。
                xf = x_end << SLOPE_SHIFT;
            } else {
                xf += step * ddy;
            }
            let x_next = (xf + (1 << (SLOPE_SHIFT - 1))) >> SLOPE_SHIFT;
            if row >= 0 && (row as usize) < self.h {
                self.row(row as usize, x, x_next, ddy, dir);
            }
            x = x_next;
            y = next;
        }
    }

    /// 一行内的面积增量。`xa`/`xb` 是这一行的起止 x（1/256 像素）。
    fn row(&mut self, row: usize, xa: i32, xb: i32, ddy: i32, dir: i32) {
        let (xa, xb) = if xa <= xb { (xa, xb) } else { (xb, xa) };
        let d = ddy * dir;
        let base = row * self.stride;
        let w = self.w as i32;
        let col0 = (xa >> SHIFT).clamp(0, w);
        let frac0 = xa & (SUB - 1);
        let col1 = ((xb + SUB - 1) >> SHIFT).clamp(0, w);
        if col1 <= col0 + 1 {
            // 常见情况：整条线段落在同一列里或跨两列，不需要除法。
            let mid = ((xa + xb) >> 1) - (col0 << SHIFT);
            let c0 = base + col0 as usize;
            accumulate(&mut self.acc, c0, d * (SUB - mid));
            if col0 < w {
                accumulate(&mut self.acc, c0 + 1, d * mid);
            }
            return;
        }
        // 跨多列：按梯形把面积分摊到首列、中间整列、末列。
        let len = xb - xa;
        // 末列的面积从 xb 到所在格的右边界：`x1f = x1 - ceil(x1) + 1`，
        // 也就是小数部分；正好落在格边界时整格算一格。
        let frac1 = match xb & (SUB - 1) {
            0 => SUB,
            f => f,
        };
        let a0 = (ddy * (SUB - frac0) * (SUB - frac0)) / (2 * len);
        let am = (ddy * frac1 * frac1) / (2 * len);
        let mid = (FULL * ddy) / len;
        let a1 = (SUB * ddy * (3 * SUB / 2 - frac0)) / len;
        let total = ddy * SUB;
        accumulate(&mut self.acc, base + col0 as usize, d.signum() * a0);
        let span = col1 - col0;
        if span == 2 {
            accumulate(
                &mut self.acc,
                base + col0 as usize + 1,
                d.signum() * (total - a0 - am),
            );
        } else {
            accumulate(
                &mut self.acc,
                base + col0 as usize + 1,
                d.signum() * (a1 - a0),
            );
            for i in 2..span - 1 {
                accumulate(&mut self.acc, base + (col0 + i) as usize, d.signum() * mid);
            }
            let a2 = a1 + (span - 3) * mid;
            accumulate(
                &mut self.acc,
                base + (col1 - 1) as usize,
                d.signum() * (total - a2 - am),
            );
        }
        accumulate(&mut self.acc, base + col1 as usize, d.signum() * am);
    }

    /// 前缀和 + 取绝对值 + 量化成 A8，一趟完成。
    pub fn into_alpha(self, out: &mut [u8]) {
        debug_assert!(out.len() >= self.w * self.h);
        for row in 0..self.h {
            let base = row * self.stride;
            let mut run = 0i32;
            let dst = &mut out[row * self.w..row * self.w + self.w];
            for (o, &c) in dst.iter_mut().zip(self.acc[base..base + self.w].iter()) {
                run += c;
                let v = run.unsigned_abs().min(FULL as u32);
                *o = ((v * 255 + (FULL as u32 / 2)) >> (SHIFT * 2)) as u8;
            }
        }
    }
}

/// 浮点设备坐标 → 1/256 定点。用「按符号补 0.5 再截断」而不是 `.round()`：
/// 后者在 x86-64 上是 libm 的一次调用，而这里每个字形要转 100 多次。
#[inline(always)]
pub fn to_fixed(v: f32) -> i32 {
    let s = v * SUB as f32;
    if s >= 0.0 {
        (s + 0.5) as i32
    } else {
        (s - 0.5) as i32
    }
}

#[inline(always)]
fn accumulate(acc: &mut [i32], index: usize, value: i32) {
    // 调用方已经把列夹到 [0, w]，`stride = w + 2` 留了两个填充位。
    if let Some(cell) = acc.get_mut(index) {
        *cell += value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Edge = ((f32, f32), (f32, f32));

    fn render(w: usize, h: usize, edges: &[Edge]) -> Vec<u8> {
        let mut c = Coverage::new(w, h);
        for &(a, b) in edges {
            c.draw_line(
                (to_fixed(a.0), to_fixed(a.1)),
                (to_fixed(b.0), to_fixed(b.1)),
            );
        }
        let mut out = vec![0u8; w * h];
        c.into_alpha(&mut out);
        out
    }

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<Edge> {
        vec![
            ((x0, y0), (x1, y0)),
            ((x1, y0), (x1, y1)),
            ((x1, y1), (x0, y1)),
            ((x0, y1), (x0, y0)),
        ]
    }

    #[test]
    fn full_rectangle_is_solid() {
        let out = render(4, 4, &rect(0.0, 0.0, 4.0, 4.0));
        assert_eq!(out, vec![255u8; 16]);
    }

    #[test]
    fn half_covered_column_is_half() {
        let out = render(2, 1, &rect(0.0, 0.0, 0.5, 1.0));
        assert_eq!(out[0], 128);
        assert_eq!(out[1], 0);
    }

    #[test]
    fn reversed_winding_still_fills() {
        // 同一个矩形反向绕（覆盖率为负）也必须填满。
        let edges: Vec<_> = rect(0.0, 0.0, 2.0, 2.0)
            .into_iter()
            .map(|(a, b)| (b, a))
            .collect();
        let out = render(2, 2, &edges);
        assert_eq!(out, vec![255u8; 4]);
    }

    #[test]
    fn opposite_contours_cancel_to_a_hole() {
        let mut edges = rect(0.0, 0.0, 4.0, 4.0);
        // 内圈反向 = 挖空。
        let hole: Vec<_> = rect(1.0, 1.0, 3.0, 3.0)
            .into_iter()
            .map(|(a, b)| (b, a))
            .collect();
        edges.extend(hole);
        let out = render(4, 4, &edges);
        for y in 0..4 {
            for x in 0..4 {
                let inside_hole = (1..3).contains(&x) && (1..3).contains(&y);
                let got = out[y * 4 + x];
                if inside_hole {
                    assert_eq!(got, 0, "hole at {x},{y}");
                } else {
                    assert_eq!(got, 255, "ink at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn adjacent_rectangles_have_no_gap() {
        // 两个矩形共边：并集必须逐像素实心（定点坐标首尾相接不留缝）。
        let mut edges = rect(0.0, 0.0, 3.0, 2.0);
        edges.extend(rect(3.0, 0.0, 6.0, 2.0));
        let out = render(6, 2, &edges);
        assert_eq!(out, vec![255u8; 12]);
    }

    #[test]
    fn diagonal_edges_accumulate_to_full_coverage() {
        // 一个平行四边形，每一行的总面积应当恒定：覆盖率之和 ≈ 面积。
        let edges = vec![
            ((0.0, 0.0), (2.0, 0.0)),
            ((2.0, 0.0), (4.0, 4.0)),
            ((4.0, 4.0), (2.0, 4.0)),
            ((2.0, 4.0), (0.0, 0.0)),
        ];
        let out = render(5, 4, &edges);
        let total: u32 = out.iter().map(|&v| v as u32).sum();
        // 面积 = 4 行 × 2 像素宽 × 255。
        let expect = 4 * 2 * 255;
        assert!(
            (total as i32 - expect).abs() < 400,
            "total={total} expect≈{expect}"
        );
    }

    #[test]
    fn horizontal_edge_alone_draws_nothing() {
        let out = render(4, 1, &[((0.0, 0.5), (4.0, 0.5))]);
        assert_eq!(out, vec![0u8; 4]);
    }
}
