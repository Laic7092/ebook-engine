//! 块级背景/边框：布局层要真的产出 `Op::Rect` / `Op::Border`，并且跨页时
//! 每一页只拿自己那一段（首段有上边框、末段有下边框，中间段只有左右）。

use ebook_format::xhtml::{build, NoAssets};
use ebook_ir::{FontId, LayoutResult, Op, Rgba8, StyledDoc};
use ebook_layout::{layout, LayoutEnv, NoImageSizes, PageConstraint, TextMeasurer};

struct Fixed;

impl TextMeasurer for Fixed {
    fn advance(&self, ch: char, _font: FontId, _size: f32) -> f32 {
        if ch == ' ' {
            4.0
        } else {
            10.0
        }
    }

    fn ascent(&self, _font: FontId, _size: f32) -> f32 {
        8.0
    }

    fn descent(&self, _font: FontId, _size: f32) -> f32 {
        2.0
    }
}

fn layout_html(css: &str, body: &str, width: f32, height: f32) -> LayoutResult {
    let html = format!(
        "<html><head><style>body{{margin:0}}p{{margin:0;padding:0;border:0;\
         line-height:20px}}{css}</style></head><body>{body}</body></html>"
    );
    let doc: StyledDoc = build(&html, 0, &mut NoAssets).expect("xhtml");
    let env = LayoutEnv {
        measurer: &Fixed,
        resources: &NoImageSizes,
    };
    let constraint = PageConstraint::new(width, height);
    layout(&doc, &env, &constraint)
}

#[test]
fn block_background_and_border_are_emitted_around_the_content() {
    let ir = layout_html(
        "div{background:#ff0000;border:2px solid #0000ff;padding:4px;margin:6px}",
        "<div>abc</div>",
        200.0,
        200.0,
    );
    let ops = &ir.display.ops;
    let background = ops
        .iter()
        .position(|op| matches!(op, Op::Rect { .. }))
        .expect("background op");
    let border = ops
        .iter()
        .position(|op| matches!(op, Op::Border(_)))
        .expect("border op");
    let first_glyph = ops
        .iter()
        .position(|op| matches!(op, Op::GlyphRun(_)))
        .expect("glyph op");
    assert!(background < border, "背景必须先于边框");
    assert!(border < first_glyph, "边框必须晚于内容之前绘制");

    let Op::Rect { rect, color } = &ops[background] else {
        unreachable!()
    };
    let Op::Border(border) = &ops[border] else {
        unreachable!()
    };
    assert_eq!(*color, Rgba8::new(255, 0, 0, 255));
    assert_eq!(rect, &border.rect, "背景默认铺满边框盒");
    assert_eq!(border.width.top, 2.0);
    assert_eq!(border.width.right, 2.0);
    assert_eq!(border.width.bottom, 2.0);
    assert_eq!(border.width.left, 2.0);
    assert_eq!(border.color, Rgba8::new(0, 0, 255, 255));

    // margin 6 + border 2 + padding 4，宽度 = 200 - 2×6。
    assert!((rect.x - 6.0).abs() < 0.01, "{rect:?}");
    assert!((rect.w - 188.0).abs() < 0.01, "{rect:?}");
    assert!(rect.h > 0.0);
}

#[test]
fn a_border_spanning_pages_is_one_op_clipped_by_each_page() {
    let text = "word ".repeat(120);
    let ir = layout_html(
        "div{background:#eeeeee;border:2px solid #333333;padding:3px}",
        &format!("<div>{text}</div>"),
        120.0,
        60.0,
    );
    assert!(ir.pages.len() > 2, "test page must span several pages");

    let borders: Vec<_> = ir
        .display
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Border(border) => Some(border),
            _ => None,
        })
        .collect();
    let backgrounds: Vec<_> = ir
        .display
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Rect { rect, .. } => Some(rect),
            _ => None,
        })
        .collect();
    assert_eq!(borders.len(), 1, "跨页边框只保留一个连续 op");
    assert_eq!(backgrounds.len(), 1, "跨页背景只保留一个连续 op");
    assert_eq!(borders[0].rect, *backgrounds[0], "背景与边框必须同盒");

    let mut seen = 0;
    for page in &ir.pages {
        let top = page.origin.y;
        let bottom = top + page.size.h;
        let rect = borders[0].rect;
        if rect.y < bottom && rect.bottom() > top {
            seen += 1;
        }
    }
    assert!(seen > 1, "每一页都应当看到同一段边框");
}
#[test]
fn background_starts_after_the_collapsed_top_margin() {
    let ir = layout_html(
        "p{margin:20px 0}div{background:#00ff00}",
        "<div><p>abc</p></div>",
        200.0,
        200.0,
    );
    let Op::Rect { rect, .. } = ir
        .display
        .ops
        .iter()
        .find(|op| matches!(op, Op::Rect { .. }))
        .expect("background")
    else {
        unreachable!()
    };
    // div 没有 border/padding，顶外边距与 p 折叠；背景从折叠后的位置开始，
    // 而不是从 0 开始把外边距也涂上。
    assert!((rect.y - 20.0).abs() < 0.01, "{rect:?}");
    let first_line = &ir.runs.lines[0];
    assert!(
        (first_line.rect.y - 20.0).abs() < 0.01,
        "{:?}",
        first_line.rect
    );
    assert!(rect.bottom() >= first_line.rect.bottom() - 0.01, "{rect:?}");
}
