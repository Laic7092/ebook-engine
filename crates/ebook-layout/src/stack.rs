//! 兄弟块的纵向堆叠与相邻外边距折叠。
//!
//! 这个模块只持有“当前 y + 待结算的折叠外边距”，不碰内容。块自己排版，
//! 堆叠负责在兄弟之间结算 margin：正边距取最大、负边距取最小，然后相加。
//!
//! 外边距的折叠规则由 [`Edges`] 描述：父块在放下一个块之前先查一次子树
//! 的 `Edges`，就知道该留多少缝。`flow::block` 因此只接收“边框盒上边”
//! 这个位置，不再需要上一个兄弟的 margin。

/// 一组相邻外边距折叠后的结果：正边距的最大值 + 负边距的最小值。
#[derive(Clone, Copy, Default)]
pub(crate) struct CollapsedMargin {
    pub(crate) positive: f32,
    pub(crate) negative: f32,
}

impl CollapsedMargin {
    pub(crate) const ZERO: Self = Self {
        positive: 0.0,
        negative: 0.0,
    };

    pub(crate) fn new(value: f32) -> Self {
        Self {
            positive: value.max(0.0),
            negative: value.min(0.0),
        }
    }

    /// 把一条新的 margin 折进来。
    pub(crate) fn add(self, value: f32) -> Self {
        Self {
            positive: self.positive.max(value.max(0.0)),
            negative: self.negative.min(value.min(0.0)),
        }
    }

    /// 合并另一组已经折叠过的 margin。
    pub(crate) fn merge(self, other: Self) -> Self {
        Self {
            positive: self.positive.max(other.positive),
            negative: self.negative.min(other.negative),
        }
    }

    pub(crate) fn value(self) -> f32 {
        self.positive + self.negative
    }
}

/// 一个块对兄弟堆叠贡献的外边距。
///
/// `top`/`bottom` 已经折叠掉从块内逃逸出来的子块外边距；`through` 表示这个
/// 块没有边框盒（空块且上下都可折叠），它的上下外边距彼此折叠、直接穿透，
/// 父级只应把它并进待结算组，不能推进游标。
#[derive(Clone, Copy, Default)]
pub(crate) struct Edges {
    pub(crate) top: CollapsedMargin,
    pub(crate) bottom: CollapsedMargin,
    pub(crate) through: bool,
}

/// 一个块容器内部的堆叠游标。
///
/// `y` 是内容区当前的下边（流坐标），`pending` 是还没结算的相邻外边距。
/// 放下一个兄弟前先 `settle`，被 inline 内容占用时 `settle` 同样适用。
pub(crate) struct Stack {
    pub(crate) y: f32,
    pub(crate) pending: CollapsedMargin,
}

impl Stack {
    pub(crate) fn new(y: f32) -> Self {
        Self {
            y,
            pending: CollapsedMargin::ZERO,
        }
    }

    /// 把 pending 结算进 `y`，返回这次下移了多少。
    pub(crate) fn settle(&mut self) -> f32 {
        let dy = self.pending.value();
        self.y += dy;
        self.pending = CollapsedMargin::ZERO;
        dy
    }

    /// 撤销一次 `settle`：inline 内容没产出时把 pending 原样还回去。
    pub(crate) fn undo(&mut self, dy: f32, pending: CollapsedMargin) {
        self.y -= dy;
        self.pending = pending;
    }
}
