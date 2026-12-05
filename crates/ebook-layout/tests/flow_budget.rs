//! 首屏预算（`layout_flow_bounded`）：产出的必须是整章排版的逐字节前缀。
//!
//! 这条不变量是“先画一屏、再排整章”的前提：同一段文本在预算内排出来的行、
//! 字形、块几何，必须和整章排版完全一样；否则首屏和滚动后的同一屏会跳。

use ebook_format::xhtml::{build, NoAssets};
use ebook_ir::{EdgesF, StyledDoc};
use ebook_layout::{
    Layout, LayoutEnv, LayoutOptions, Mode, NoImageSizes, PageConstraint, StubMeasurer,
};

fn doc(body: &str) -> StyledDoc {
    let html = format!(
        "<html><head><style>body{{margin:0}}p{{margin:0;line-height:24px}}\
         </style></head><body>{body}</body></html>"
    );
    build(&html, 0, &mut NoAssets).expect("xhtml")
}

fn flow_options() -> LayoutOptions {
    LayoutOptions {
        mode: Mode::Flow,
        ..LayoutOptions::default()
    }
}

fn full(doc: &StyledDoc) -> ebook_ir::LayoutResult {
    let env = LayoutEnv {
        measurer: &StubMeasurer,
        resources: &NoImageSizes,
    };
    let c = PageConstraint::new(600.0, 800.0).with_margin(EdgesF::all(24.0));
    Layout::new().layout_with(doc, &env, &c, &flow_options())
}

fn bounded(doc: &StyledDoc, budget: f32) -> ebook_ir::LayoutResult {
    let env = LayoutEnv {
        measurer: &StubMeasurer,
        resources: &NoImageSizes,
    };
    let c = PageConstraint::new(600.0, 800.0).with_margin(EdgesF::all(24.0));
    Layout::new().layout_flow_bounded(doc, &env, &c, &flow_options(), budget)
}

fn paragraph(sentences: usize) -> String {
    let mut text = String::new();
    for index in 0..sentences {
        text.push_str(&format!(
            "Sentence number {index} exists so the flow has plenty of lines to break. "
        ));
    }
    text
}

#[test]
fn bounded_flow_covers_the_budget() {
    let doc = doc(&format!("<p>{}</p>", paragraph(200)));
    let full = full(&doc);
    let budget = 640.0;
    let part = bounded(&doc, budget);

    assert!(full.pages[0].size.h > budget * 3.0, "整章要高过预算很多");
    assert_eq!(part.pages.len(), 1);
    assert!(part.truncated, "前缀必须明确标记为截断");
    assert!(
        part.pages[0].size.h >= budget,
        "覆盖高度 {} 不够预算 {budget}",
        part.pages[0].size.h
    );
    assert!(
        part.runs.lines.len() < full.runs.lines.len(),
        "预算应该真的少排一些行"
    );
    assert!(
        !part
            .issues
            .iter()
            .any(|issue| issue.detail.as_deref() == Some("max_lines")),
        "首屏预算不是 max_lines 超限"
    );
    // 产出的 op 只覆盖前缀：预算不会把后面的行也组装进来。
    assert!(part.display.ops.len() < full.display.ops.len());
    assert_eq!(part.display.ops.len(), part.runs.lines.len());
}

#[test]
fn bounded_flow_is_a_prefix_of_the_full_flow() {
    let doc = doc(&format!("<p>{}</p>", paragraph(120)));
    let full = full(&doc);
    let part = bounded(&doc, 512.0);
    let n = part.runs.lines.len();
    assert!(n > 2 && n < full.runs.lines.len());

    // 尾部留几行余量：预算可能在段中收手，最后一行还带着均排/孤字修复的
    // 局部改动；落在预算带里的行必须逐字段相同。
    for (index, (a, b)) in part
        .runs
        .lines
        .iter()
        .zip(full.runs.lines.iter())
        .enumerate()
    {
        if index + 2 >= n {
            break;
        }
        assert_eq!(a, b, "第 {index} 行在预算排版里变了");
    }

    // op 前缀：同样留 4 条余量，并且逐段比对 op 引用的字形数据。
    let part_ops = part.display.ops.len();
    assert!(part_ops <= full.display.ops.len());
    let safe = part_ops.saturating_sub(4);
    for index in 0..safe {
        let a = &part.display.ops[index];
        let b = &full.display.ops[index];
        assert_eq!(a, b, "op {index}");
        if let ebook_ir::Op::GlyphRun(run) = a {
            let range = run.glyphs.as_range();
            assert_eq!(
                &part.display.glyphs[range.clone()],
                &full.display.glyphs[range],
                "op {index} 的字形数据变了"
            );
        }
    }

    // 覆盖高度是真的：最后一条安全行必须落在预算里。
    let last = &part.runs.lines[safe.min(n - 1)];
    assert!(last.rect.bottom() <= part.pages[0].size.h + 0.01);
}

#[test]
fn a_budget_past_the_end_changes_nothing() {
    let doc = doc(&format!("<p>{}</p>", paragraph(30)));
    let full = full(&doc);
    let part = bounded(&doc, full.pages[0].size.h + 100.0);
    assert!(!part.truncated, "预算足够时不应截断");
    assert_eq!(
        ebook_ir::codec::to_bytes(&part).unwrap(),
        ebook_ir::codec::to_bytes(&full).unwrap(),
        "预算够大时结果必须与整章排版逐字节相同"
    );
}

#[test]
fn tiny_budget_still_produces_a_valid_page() {
    let doc = doc(&format!("<p>{}</p>", paragraph(10)));
    let part = bounded(&doc, 1.0);
    assert_eq!(part.pages.len(), 1);
    // 至少一行：预算再小也要有内容可画，否则宿主会拿到空首屏。
    // 断行可能多看一行（孤字/寡行判定），所以不要求正好一条。
    assert!(!part.runs.lines.is_empty());
    assert_eq!(part.pages[0].lines.len as usize, part.runs.lines.len());
}
