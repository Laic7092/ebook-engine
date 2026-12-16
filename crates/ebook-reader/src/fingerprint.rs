//! 排版输入指纹：持久化缓存键的输入部分。
//!
//! 覆盖文档结构（节点、样式全字段、parent、子区间、锚点、链接、children、
//! 正文、图片元数据、meta）、字体摘要、页面约束与调用方策略版本。所有 f32
//! 都按 `to_bits` 参与，`-0.0` / `0.0` 不会被吞掉。
//!
//! 哈希用 FNV-1a。这里不需要密码学强度：键碰撞最多导致一次错误命中。

use ebook_ir::{
    Anchor, Border, BreakPolicy, ComputedStyle, FontFamilies, FontSpec, ImageMeta, Len, LineHeight,
    ListStyle, Node, NodeKind, SizeF, StyledDoc, TextStyle, VerticalAlign,
};
use ebook_layout::PageConstraint;

/// 排版输入指纹。`fonts` 是调用方算好的字体集合摘要（`FontBook::fingerprint`）。
pub(crate) fn fingerprint_with_fonts(
    doc: &StyledDoc,
    fonts: Option<u64>,
    c: &PageConstraint,
    policy_rev: u32,
) -> u64 {
    let mut h = Fnv::new();
    // 域分隔：不同输入类型进同一个哈希也不会结构性碰撞。
    h.str("ebook-layout-cache-v1");
    hash_doc(&mut h, doc);
    match fonts {
        Some(digest) => {
            h.u8(1);
            h.u64(digest);
        }
        None => h.u8(0),
    }
    h.f32(c.page.w);
    h.f32(c.page.h);
    h.f32(c.margin.top);
    h.f32(c.margin.right);
    h.f32(c.margin.bottom);
    h.f32(c.margin.left);
    h.u8(c.writing_mode as u8);
    h.u32(policy_rev);
    h.finish()
}

fn hash_doc(h: &mut Fnv, doc: &StyledDoc) {
    h.u32(doc.meta.spine);
    hash_opt_str(h, doc.meta.title.as_deref());
    hash_opt_str(h, doc.meta.lang.as_deref());
    h.u8(doc.meta.dir as u8);
    h.u8(doc.meta.writing_mode as u8);

    h.u32(doc.nodes.len() as u32);
    for node in &doc.nodes {
        hash_node(h, node);
    }

    h.u32(doc.children.len() as u32);
    for &child in &doc.children {
        h.u32(child);
    }

    h.u32(doc.text.len() as u32);
    h.bytes(doc.text.as_bytes());

    h.u32(doc.images.len() as u32);
    for image in &doc.images {
        hash_image(h, image);
    }

    h.u32(doc.root);
}

fn hash_node(h: &mut Fnv, node: &Node) {
    match &node.kind {
        NodeKind::Element(tag) => {
            h.u8(0);
            h.u8(*tag as u8);
        }
        NodeKind::Text(span) => {
            h.u8(1);
            h.u32(span.start);
            h.u32(span.len);
        }
        NodeKind::LineBreak => h.u8(2),
        NodeKind::Image(id) => {
            h.u8(3);
            h.u16(*id);
        }
        NodeKind::Ruby { base, rt } => {
            h.u8(4);
            h.u32(base.start);
            h.u32(base.len);
            h.u32(rt.start);
            h.u32(rt.len);
        }
    }
    hash_style(h, &node.style);
    match node.parent {
        Some(parent) => {
            h.u8(1);
            h.u32(parent);
        }
        None => h.u8(0),
    }
    h.u32(node.first_child);
    h.u32(node.child_len);
    match &node.src {
        Some(anchor) => {
            h.u8(1);
            hash_anchor(h, anchor);
        }
        None => h.u8(0),
    }
    hash_opt_str(h, node.link.as_deref());
}

fn hash_anchor(h: &mut Fnv, anchor: &Anchor) {
    h.u32(anchor.spine);
    h.u32(anchor.path.len() as u32);
    for step in &anchor.path {
        h.u16(*step);
    }
    h.u32(anchor.offset);
}

fn hash_image(h: &mut Fnv, image: &ImageMeta) {
    match image.size {
        Some(size) => {
            h.u8(1);
            hash_size(h, size);
        }
        None => h.u8(0),
    }
    hash_opt_str(h, image.mime.as_deref());
    hash_opt_str(h, image.alt.as_deref());
    hash_opt_str(h, image.src.as_deref());
}

fn hash_size(h: &mut Fnv, size: SizeF) {
    h.f32(size.w);
    h.f32(size.h);
}

fn hash_style(h: &mut Fnv, style: &ComputedStyle) {
    h.u8(style.display as u8);
    hash_len(h, style.width);
    hash_len(h, style.height);
    hash_sides(h, &style.margin);
    hash_sides(h, &style.padding);
    hash_border(h, &style.border);
    hash_font_spec(h, &style.font);
    hash_line_height(h, style.line_height);
    hash_text_style(h, &style.text);
    hash_color(h, style.color);
    match style.background {
        Some(color) => {
            h.u8(1);
            hash_color(h, color);
        }
        None => h.u8(0),
    }
    h.u8(style.writing_mode as u8);
    h.u8(style.dir as u8);
    hash_break_policy(h, &style.brk);
    match style.list {
        Some(list) => {
            h.u8(1);
            hash_list(h, list);
        }
        None => h.u8(0),
    }
}

fn hash_border(h: &mut Fnv, border: &Border) {
    hash_sides(h, &border.width);
    hash_color(h, border.color);
}

fn hash_list(h: &mut Fnv, list: ListStyle) {
    h.u8(list.ordered as u8);
    h.u16(list.start);
}

fn hash_sides(h: &mut Fnv, sides: &ebook_ir::Sides) {
    hash_len(h, sides.top);
    hash_len(h, sides.right);
    hash_len(h, sides.bottom);
    hash_len(h, sides.left);
}

fn hash_len(h: &mut Fnv, len: Len) {
    match len {
        Len::Auto => h.u8(0),
        Len::Px(v) => {
            h.u8(1);
            h.f32(v);
        }
        Len::Pct(v) => {
            h.u8(2);
            h.f32(v);
        }
        Len::Em(v) => {
            h.u8(3);
            h.f32(v);
        }
        Len::Rem(v) => {
            h.u8(4);
            h.f32(v);
        }
    }
}

fn hash_line_height(h: &mut Fnv, height: LineHeight) {
    match height {
        LineHeight::Normal => h.u8(0),
        LineHeight::Px(v) => {
            h.u8(1);
            h.f32(v);
        }
        LineHeight::Mul(v) => {
            h.u8(2);
            h.f32(v);
        }
    }
}

fn hash_font_spec(h: &mut Fnv, font: &FontSpec) {
    h.u16(font.font.0);
    h.f32(font.size);
    h.u16(font.weight);
    h.u8(font.style as u8);
    hash_families(h, &font.families);
}

fn hash_families(h: &mut Fnv, families: &FontFamilies) {
    h.u32(families.len() as u32);
    for family in families.iter() {
        h.str(family.as_str());
    }
}

fn hash_text_style(h: &mut Fnv, text: &TextStyle) {
    h.u8(text.align as u8);
    hash_len(h, text.indent);
    h.f32(text.letter_spacing);
    h.f32(text.word_spacing);
    h.u8(text.white_space as u8);
    h.u8(text.word_break as u8);
    h.u8(text.hyphens as u8);
    h.u8(text.transform as u8);
    hash_vertical_align(h, text.vertical_align);
    h.u8(text.rules.spacing_trim as u8);
    h.u8(text.rules.hanging_punctuation as u8);
    h.u8(text.rules.autospacing as u8);
    h.u8(text.underline as u8);
}

fn hash_vertical_align(h: &mut Fnv, align: VerticalAlign) {
    match align {
        VerticalAlign::Baseline => h.u8(0),
        VerticalAlign::Super => h.u8(1),
        VerticalAlign::Sub => h.u8(2),
        VerticalAlign::Top => h.u8(3),
        VerticalAlign::Middle => h.u8(4),
        VerticalAlign::Bottom => h.u8(5),
        VerticalAlign::TextTop => h.u8(6),
        VerticalAlign::TextBottom => h.u8(7),
        VerticalAlign::Len(len) => {
            h.u8(8);
            hash_len(h, len);
        }
    }
}

fn hash_break_policy(h: &mut Fnv, policy: &BreakPolicy) {
    h.u8(policy.before as u8);
    h.u8(policy.after as u8);
    h.u8(policy.inside as u8);
    h.u16(policy.orphans);
    h.u16(policy.widows);
}

fn hash_color(h: &mut Fnv, color: ebook_ir::Rgba8) {
    h.u8(color.r);
    h.u8(color.g);
    h.u8(color.b);
    h.u8(color.a);
}

fn hash_opt_str(h: &mut Fnv, value: Option<&str>) {
    match value {
        Some(value) => {
            h.u8(1);
            h.str(value);
        }
        None => h.u8(0),
    }
}

/// FNV-1a，64 位。只在本 crate 内使用，参数固定，跨平台结果一致。
struct Fnv(u64);

impl Fnv {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    fn new() -> Self {
        Self(Self::OFFSET)
    }

    fn u8(&mut self, value: u8) {
        self.0 ^= value as u64;
        self.0 = self.0.wrapping_mul(Self::PRIME);
    }

    fn u16(&mut self, value: u16) {
        for byte in value.to_le_bytes() {
            self.u8(byte);
        }
    }

    fn u32(&mut self, value: u32) {
        for byte in value.to_le_bytes() {
            self.u8(byte);
        }
    }

    fn u64(&mut self, value: u64) {
        for byte in value.to_le_bytes() {
            self.u8(byte);
        }
    }

    fn f32(&mut self, value: f32) {
        self.u32(value.to_bits());
    }

    fn bytes(&mut self, value: &[u8]) {
        for &byte in value {
            self.u8(byte);
        }
    }

    /// 先哈希长度再哈希字节：`["ab", "c"]` 与 `["a", "bc"]` 不会撞。
    fn str(&mut self, value: &str) {
        self.u32(value.len() as u32);
        self.bytes(value.as_bytes());
    }

    fn finish(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ebook_ir::{
        Anchor, ComputedStyle, Dir, Display, EdgesF, FontId, FontSpec, FontStyle, ImageMeta, Len,
        LineHeight, ListStyle, Node, NodeKind, Rgba8, SizeF, Span, StyledDoc, Tag, TextAlign,
        TextTransform, VerticalAlign, WhiteSpace, WordBreak, WritingMode,
    };

    fn node(kind: NodeKind, style: ComputedStyle, parent: Option<u32>) -> Node {
        Node {
            kind,
            style,
            parent,
            first_child: 0,
            child_len: 0,
            src: None,
            link: None,
        }
    }

    /// root -> <p> -> text。节点下标：0 root，1 p，2 text。
    fn base_doc() -> StyledDoc {
        let mut doc = StyledDoc::default();
        doc.meta.spine = 1;
        doc.meta.title = Some(String::from("demo"));
        doc.meta.lang = Some(String::from("en"));
        let root = doc.push_node(node(
            NodeKind::Element(Tag::Root),
            ComputedStyle::default(),
            None,
        ));
        doc.root = root;
        let block = doc.push_node(node(
            NodeKind::Element(Tag::P),
            ComputedStyle::default(),
            Some(root),
        ));
        let start = doc.text.len() as u32;
        doc.text.push_str("winter road lantern");
        let style = ComputedStyle::inline(
            FontSpec {
                font: FontId(0),
                size: 16.0,
                weight: 400,
                ..Default::default()
            },
            Rgba8::BLACK,
            Dir::Ltr,
        );
        let text = doc.push_node(node(
            NodeKind::Text(Span::new(start, doc.text.len() as u32 - start)),
            style,
            Some(block),
        ));
        doc.set_kids(block, &[text]);
        doc.set_kids(root, &[block]);
        doc.images.push(ImageMeta::default());
        doc
    }

    fn constraint() -> PageConstraint {
        PageConstraint::new(600.0, 800.0).with_margin(EdgesF::all(24.0))
    }

    fn key(doc: &StyledDoc, fonts: Option<u64>, c: &PageConstraint, rev: u32) -> u64 {
        fingerprint_with_fonts(doc, fonts, c, rev)
    }

    #[test]
    fn same_input_same_key() {
        let doc = base_doc();
        let c = constraint();
        assert_eq!(key(&doc, Some(11), &c, 3), key(&doc, Some(11), &c, 3));
        assert_ne!(key(&doc, Some(11), &c, 3), key(&doc, Some(12), &c, 3));
        assert_ne!(key(&doc, Some(11), &c, 3), key(&doc, None, &c, 3));
    }

    #[test]
    fn every_hashed_field_changes_the_key() {
        let doc = base_doc();
        let c = constraint();
        let expected = key(&doc, Some(11), &c, 0);

        type Mutation = Box<dyn Fn(&mut StyledDoc)>;
        #[allow(clippy::type_complexity)]
        let mutations: Vec<(&str, Mutation)> = vec![
            (
                "display",
                Box::new(|d| d.node_mut(1).style.display = Display::InlineBlock),
            ),
            (
                "width",
                Box::new(|d| d.node_mut(1).style.width = Len::Px(123.0)),
            ),
            (
                "height",
                Box::new(|d| d.node_mut(1).style.height = Len::Pct(50.0)),
            ),
            (
                "margin",
                Box::new(|d| d.node_mut(1).style.margin.top = Len::Em(1.0)),
            ),
            (
                "padding",
                Box::new(|d| d.node_mut(1).style.padding.left = Len::Px(3.0)),
            ),
            (
                "border width",
                Box::new(|d| d.node_mut(1).style.border.width.top = Len::Px(2.0)),
            ),
            (
                "border color",
                Box::new(|d| d.node_mut(1).style.border.color.g = 9),
            ),
            (
                "font id",
                Box::new(|d| d.node_mut(2).style.font.font = FontId(2)),
            ),
            (
                "font size",
                Box::new(|d| d.node_mut(2).style.font.size = 17.5),
            ),
            (
                "font weight",
                Box::new(|d| d.node_mut(2).style.font.weight = 700),
            ),
            (
                "font style",
                Box::new(|d| d.node_mut(2).style.font.style = FontStyle::Italic),
            ),
            (
                "font family",
                Box::new(|d| {
                    d.node_mut(2).style.font.families.push("Other");
                }),
            ),
            (
                "line height",
                Box::new(|d| d.node_mut(1).style.line_height = LineHeight::Mul(1.4)),
            ),
            (
                "text align",
                Box::new(|d| d.node_mut(1).style.text.align = TextAlign::Justify),
            ),
            (
                "text indent",
                Box::new(|d| d.node_mut(1).style.text.indent = Len::Px(8.0)),
            ),
            (
                "letter spacing",
                Box::new(|d| d.node_mut(1).style.text.letter_spacing = 0.5),
            ),
            (
                "word spacing",
                Box::new(|d| d.node_mut(1).style.text.word_spacing = 0.5),
            ),
            (
                "white space",
                Box::new(|d| d.node_mut(1).style.text.white_space = WhiteSpace::Pre),
            ),
            (
                "word break",
                Box::new(|d| d.node_mut(1).style.text.word_break = WordBreak::BreakAll),
            ),
            (
                "hyphens",
                Box::new(|d| d.node_mut(1).style.text.hyphens = true),
            ),
            (
                "transform",
                Box::new(|d| d.node_mut(1).style.text.transform = TextTransform::Uppercase),
            ),
            (
                "vertical align",
                Box::new(|d| d.node_mut(1).style.text.vertical_align = VerticalAlign::Super),
            ),
            (
                "spacing trim",
                Box::new(|d| d.node_mut(1).style.text.rules.spacing_trim = true),
            ),
            (
                "hanging punctuation",
                Box::new(|d| d.node_mut(1).style.text.rules.hanging_punctuation = true),
            ),
            (
                "autospacing",
                Box::new(|d| d.node_mut(1).style.text.rules.autospacing = true),
            ),
            (
                "underline",
                Box::new(|d| d.node_mut(1).style.text.underline = true),
            ),
            ("color", Box::new(|d| d.node_mut(1).style.color.r = 7)),
            (
                "background",
                Box::new(|d| d.node_mut(1).style.background = Some(Rgba8::WHITE)),
            ),
            (
                "writing mode",
                Box::new(|d| d.node_mut(1).style.writing_mode = WritingMode::VerticalRl),
            ),
            ("dir", Box::new(|d| d.node_mut(1).style.dir = Dir::Rtl)),
            (
                "break before",
                Box::new(|d| d.node_mut(1).style.brk.before = ebook_ir::Break::Always),
            ),
            ("orphans", Box::new(|d| d.node_mut(1).style.brk.orphans = 3)),
            ("widows", Box::new(|d| d.node_mut(1).style.brk.widows = 3)),
            (
                "list",
                Box::new(|d| {
                    d.node_mut(1).style.list = Some(ListStyle {
                        ordered: true,
                        start: 2,
                    })
                }),
            ),
            (
                "link",
                Box::new(|d| d.node_mut(2).link = Some(String::from("ch2.xhtml"))),
            ),
            (
                "anchor",
                Box::new(|d| {
                    d.node_mut(2).src = Some(Anchor {
                        spine: 1,
                        path: vec![0, 1],
                        offset: 4,
                    })
                }),
            ),
            (
                "node kind",
                Box::new(|d| d.node_mut(2).kind = NodeKind::Text(Span::new(1, 4))),
            ),
            (
                "node style",
                Box::new(|d| d.node_mut(2).style.font.weight = 500),
            ),
            ("parent", Box::new(|d| d.node_mut(2).parent = Some(0))),
            ("text byte", Box::new(|d| d.text.replace_range(0..1, "W"))),
            (
                "text length",
                Box::new(|d| {
                    d.text.push('!');
                }),
            ),
            (
                "children",
                Box::new(|d| {
                    d.children.clear();
                }),
            ),
            (
                "node count",
                Box::new(|d| {
                    d.push_node(node(
                        NodeKind::Element(Tag::Div),
                        ComputedStyle::default(),
                        Some(0),
                    ));
                }),
            ),
            ("spine", Box::new(|d| d.meta.spine = 9)),
            (
                "title",
                Box::new(|d| d.meta.title = Some(String::from("other"))),
            ),
            ("language", Box::new(|d| d.meta.lang = None)),
            ("meta dir", Box::new(|d| d.meta.dir = Dir::Rtl)),
            (
                "meta writing mode",
                Box::new(|d| d.meta.writing_mode = WritingMode::VerticalLr),
            ),
            ("root", Box::new(|d| d.root = 1)),
            (
                "image meta",
                Box::new(|d| d.images[0].size = Some(SizeF::new(64.0, 32.0))),
            ),
            (
                "image alt",
                Box::new(|d| d.images[0].alt = Some(String::from("cover"))),
            ),
            (
                "image src",
                Box::new(|d| d.images[0].src = Some(String::from("images/cover.jpg"))),
            ),
        ];

        for (name, mutate) in mutations {
            let mut changed = doc.clone();
            mutate(&mut changed);
            assert_ne!(
                key(&changed, Some(11), &c, 0),
                expected,
                "changing {name} did not change the cache key"
            );
        }
    }

    #[test]
    fn constraint_and_policy_are_part_of_the_key() {
        let doc = base_doc();
        let c = constraint();
        let expected = key(&doc, Some(11), &c, 0);

        let variants = [
            PageConstraint::new(601.0, 800.0).with_margin(EdgesF::all(24.0)),
            PageConstraint::new(600.0, 801.0).with_margin(EdgesF::all(24.0)),
            PageConstraint::new(600.0, 800.0).with_margin(EdgesF::all(25.0)),
            PageConstraint::new(600.0, 800.0).with_margin(EdgesF {
                top: 24.0,
                right: 24.0,
                bottom: 24.0,
                left: 25.0,
            }),
        ];
        for variant in variants {
            assert_ne!(key(&doc, Some(11), &variant, 0), expected);
        }
        assert_ne!(key(&doc, Some(11), &c, 1), expected);

        let mut c2 = constraint();
        c2.writing_mode = WritingMode::VerticalRl;
        assert_ne!(key(&doc, Some(11), &c2, 0), expected);
    }
}
