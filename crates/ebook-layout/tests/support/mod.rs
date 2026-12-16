#![allow(dead_code)]

use ebook_ir::{
    Anchor, ComputedStyle, Dir, FontId, FontSpec, LineHeight, Node, NodeId, NodeKind, Rgba8,
    StyledDoc,
};

pub fn push(
    doc: &mut StyledDoc,
    kind: NodeKind,
    style: ComputedStyle,
    parent: Option<NodeId>,
) -> NodeId {
    doc.push_node(Node {
        kind,
        style,
        parent,
        first_child: 0,
        child_len: 0,
        src: Some(Anchor::default()),
        link: None,
    })
}

pub fn set_kids(doc: &mut StyledDoc, parent: NodeId, kids: &[NodeId]) {
    doc.set_kids(parent, kids);
    for (index, &kid) in kids.iter().enumerate() {
        doc.node_mut(kid).parent = Some(parent);
        doc.node_mut(kid).src = Some(Anchor {
            spine: 0,
            path: [index as u16].to_vec(),
            offset: 0,
        });
    }
}

pub fn block_style(line_height: f32, dir: Dir) -> ComputedStyle {
    ComputedStyle {
        dir,
        font: FontSpec {
            font: FontId(0),
            size: 10.0,
            weight: 400,
            ..FontSpec::default()
        },
        line_height: LineHeight::Px(line_height),
        ..ComputedStyle::default()
    }
}

pub fn inline_style(dir: Dir) -> ComputedStyle {
    ComputedStyle::inline(
        FontSpec {
            font: FontId(0),
            size: 10.0,
            weight: 400,
            ..FontSpec::default()
        },
        Rgba8::BLACK,
        dir,
    )
}
