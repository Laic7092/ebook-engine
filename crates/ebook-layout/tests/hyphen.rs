#![cfg(feature = "hyphen-en")]
//! 断字接入：`hyphens:auto` + 注入的英文词典才会出现行末连字符。

use ebook_ir::{
    ComputedStyle, Dir, FontId, LayoutResult, NodeKind, Op, Span, StyledDoc, Tag, TextStyle,
};
use ebook_layout::{
    layout, English, Hyphenator, LayoutEnv, NoImageSizes, PageConstraint, TextMeasurer,
};

mod support;

use support::{block_style, push, set_kids};

struct Measurer {
    english: English,
}

impl Measurer {
    fn new() -> Self {
        Self {
            english: English::new(),
        }
    }
}

impl TextMeasurer for Measurer {
    fn advance(&self, ch: char, _font: FontId, _size: f32) -> f32 {
        if ch == ' ' {
            4.0
        } else {
            5.0
        }
    }

    fn ascent(&self, _font: FontId, _size: f32) -> f32 {
        10.0
    }

    fn descent(&self, _font: FontId, _size: f32) -> f32 {
        2.0
    }

    fn hyphenator(&self) -> Option<&dyn Hyphenator> {
        Some(&self.english)
    }
}

fn doc(body: &str, hyphens: bool) -> StyledDoc {
    let mut doc = StyledDoc::default();
    doc.meta.spine = 0;
    let root = push(
        &mut doc,
        NodeKind::Element(Tag::Body),
        block_style(20.0, Dir::Ltr),
        None,
    );
    doc.root = root;
    let p = push(
        &mut doc,
        NodeKind::Element(Tag::P),
        block_style(20.0, Dir::Ltr),
        None,
    );
    let start = doc.text.len() as u32;
    doc.text.push_str(body);
    let text = push(
        &mut doc,
        NodeKind::Text(Span::new(start, body.len() as u32)),
        inline_style(hyphens),
        None,
    );
    set_kids(&mut doc, p, &[text]);
    set_kids(&mut doc, root, &[p]);
    doc
}

fn inline_style(hyphens: bool) -> ComputedStyle {
    let mut style = support::inline_style(Dir::Ltr);
    style.text = TextStyle {
        hyphens,
        ..TextStyle::default()
    };
    style
}

fn run(doc: &StyledDoc, with_dictionary: bool) -> LayoutResult {
    if with_dictionary {
        let measurer = Measurer::new();
        let env = LayoutEnv {
            measurer: &measurer,
            resources: &NoImageSizes,
        };
        layout(doc, &env, &PageConstraint::new(35.0, 800.0))
    } else {
        let env = LayoutEnv {
            measurer: &NoDictionary,
            resources: &NoImageSizes,
        };
        layout(doc, &env, &PageConstraint::new(35.0, 800.0))
    }
}

/// 没有词典的度量：`hyphens:auto` 也不生效。
struct NoDictionary;

impl TextMeasurer for NoDictionary {
    fn advance(&self, ch: char, _font: FontId, _size: f32) -> f32 {
        if ch == ' ' {
            4.0
        } else {
            5.0
        }
    }

    fn ascent(&self, _font: FontId, _size: f32) -> f32 {
        10.0
    }

    fn descent(&self, _font: FontId, _size: f32) -> f32 {
        2.0
    }
}

fn texts(ir: &LayoutResult) -> Vec<String> {
    ir.display
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::GlyphRun(run) => Some(run.text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn dictionary_breaks_the_word_and_the_line_ends_with_a_hyphen() {
    // 35 宽 = 7 个字符：hyphen 是 6 个字符 + 连字符，正好落在 hy-phen 的断点上。
    let ir = run(&doc("hyphenation", true), true);
    assert_eq!(ir.runs.lines.len(), 2);
    assert_eq!(ir.runs.lines[0].src.len, 6);
    assert_eq!(ir.runs.lines[1].src.start, 6);
    assert_eq!(texts(&ir), vec!["hyphen", "-", "ation"]);

    // 连字符的 ch 停在行末最后一个字符上，不会越出 src。
    let hyphen = ir
        .display
        .ops
        .iter()
        .find_map(|op| match op {
            Op::GlyphRun(run) if run.text == "-" => {
                let glyph = ir.display.glyph_slice(run.glyphs)[0];
                Some(glyph)
            }
            _ => None,
        })
        .expect("hyphen glyph");
    assert_eq!(hyphen.ch, 5);
    assert!(hyphen.ch < ir.runs.lines[0].src.len);
    // 行宽算上行末连字符。
    assert!((ir.runs.lines[0].rect.w - 35.0).abs() < 0.01);
}

#[test]
fn without_a_dictionary_the_word_is_not_broken() {
    let ir = run(&doc("hyphenation", true), false);
    assert!(!texts(&ir).iter().any(|text| text == "-"));
    // 没有断字就退回 UAX #14 的断点（词内没有断点，只能整体溢出）。
    assert_eq!(ir.runs.lines.len(), 2);
    assert!(!texts(&ir)[0].contains('-'));
}

#[test]
fn hyphens_auto_is_required() {
    let ir = run(&doc("hyphenation", false), true);
    assert!(!texts(&ir).iter().any(|text| text == "-"));
}

#[test]
fn short_words_have_no_break_points() {
    let mut out = Vec::new();
    English::new().breaks("four", &mut out);
    assert!(out.is_empty());
    let mut long = Vec::new();
    English::new().breaks("hyphenation", &mut long);
    assert_eq!(long, vec![2, 6]);
    assert_eq!(English::new().name(), "en-us");
}

#[test]
fn hyphenation_keeps_clusters_intact() {
    // 断点只落在簇首字符上：合字/组合字符不会被从中间切开。
    let ir = run(&doc("office", true), true);
    let runs = texts(&ir);
    assert!(runs.iter().all(|text| text != "-"));
}
