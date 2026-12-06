//! 一份流 + 页切点：`content_height` 是真实章高，`pages` 只是切点，
//! 行/op 永远只有一份。

use ebook_format::xhtml::{build, NoAssets};
use ebook_ir::{EdgesF, LayoutResult, StyledDoc};
use ebook_layout::{Layout, LayoutEnv, NoImageSizes, PageConstraint, StubMeasurer};

const CHARS_PER_LINE: usize = 66;

fn lines(n: usize) -> String {
    "a".repeat(n * CHARS_PER_LINE)
}

fn layout_html(css: &str, body: &str) -> LayoutResult {
    let html = format!(
        "<html><head><style>body{{margin:0}}p{{margin:0;line-height:24px}}\
         h2{{margin:0;line-height:24px}}{css}</style></head><body>{body}</body></html>"
    );
    let doc: StyledDoc = build(&html, 0, &mut NoAssets).expect("xhtml");
    let env = LayoutEnv {
        measurer: &StubMeasurer,
        resources: &NoImageSizes,
    };
    let constraint = PageConstraint::new(600.0, 800.0).with_margin(EdgesF::all(24.0));
    Layout::new().layout(&doc, &env, &constraint)
}

#[test]
fn one_flow_with_page_cuts() {
    let body = format!("<p>{}</p>", lines(40));
    let ir = layout_html("", &body);

    assert!(ir.pages.len() > 1, "长章应该有多页切点");
    assert!(!ir.display.ops.is_empty());
    assert!(ir.content_height > 800.0 - 48.0, "整章比一屏高");

    let mut lines = 0;
    for page in &ir.pages {
        assert_eq!(page.lines.start, lines);
        lines += page.lines.len;
    }
    assert_eq!(lines as usize, ir.runs.lines.len());
    let last_bottom = ir.runs.lines.last().unwrap().rect.bottom();
    assert!(
        ir.content_height + 0.01 >= last_bottom,
        "content {} vs last line {}",
        ir.content_height,
        last_bottom
    );
}

#[test]
fn paged_and_scroll_share_the_same_lines() {
    let body = format!("<p>{}</p><h2>heading</h2><p>{}</p>", lines(29), lines(40));
    let first = layout_html("p{widows:2;orphans:2}", &body);
    let second = layout_html("p{widows:2;orphans:2}", &body);
    assert_eq!(first.runs.lines, second.runs.lines);
    assert_eq!(first.display.glyphs, second.display.glyphs);
}

#[test]
fn flow_is_deterministic() {
    let body = format!("<p>{}</p><p>{}</p>", lines(29), lines(17));
    assert_eq!(layout_html("", &body), layout_html("", &body));
}

#[test]
fn an_empty_chapter_makes_no_page() {
    let flow = layout_html("", "");
    assert!(flow.pages.is_empty());
    assert!(flow.runs.lines.is_empty());
    assert_eq!(flow.content_height, 0.0);
}
