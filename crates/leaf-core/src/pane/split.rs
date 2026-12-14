use crate::pane::{Pane, PaneId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitSlot {
    Primary,
    Secondary,
}

/// Strictly vertical non-recursive Dual Split.
#[derive(Debug, Clone)]
pub enum SplitLayout {
    Single(Pane),
    Dual {
        primary: Pane,
        secondary: Pane,
        ratio: f32,
    },
}

impl SplitLayout {
    pub fn is_dual(&self) -> bool {
        matches!(self, SplitLayout::Dual { .. })
    }

    pub fn active_pane(&self, slot: SplitSlot) -> &Pane {
        match self {
            SplitLayout::Single(p) => p,
            SplitLayout::Dual {
                primary, secondary, ..
            } => match slot {
                SplitSlot::Primary => primary,
                SplitSlot::Secondary => secondary,
            },
        }
    }

    pub fn active_pane_mut(&mut self, slot: SplitSlot) -> &mut Pane {
        match self {
            SplitLayout::Single(p) => p,
            SplitLayout::Dual {
                primary, secondary, ..
            } => match slot {
                SplitSlot::Primary => primary,
                SplitSlot::Secondary => secondary,
            },
        }
    }

    pub fn pane_by_id(&self, id: PaneId) -> Option<&Pane> {
        match self {
            SplitLayout::Single(p) => (p.id == id).then_some(p),
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                if primary.id == id {
                    Some(primary)
                } else if secondary.id == id {
                    Some(secondary)
                } else {
                    None
                }
            }
        }
    }

    pub fn pane_by_id_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        match self {
            SplitLayout::Single(p) => (p.id == id).then_some(p),
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                if primary.id == id {
                    Some(primary)
                } else if secondary.id == id {
                    Some(secondary)
                } else {
                    None
                }
            }
        }
    }

    pub fn iter(&self) -> Vec<&Pane> {
        match self {
            SplitLayout::Single(p) => vec![p],
            SplitLayout::Dual {
                primary, secondary, ..
            } => vec![primary, secondary],
        }
    }

    pub fn iter_mut(&mut self) -> Vec<&mut Pane> {
        match self {
            SplitLayout::Single(p) => vec![p],
            SplitLayout::Dual {
                primary, secondary, ..
            } => vec![primary, secondary],
        }
    }

    pub fn swap_panes(&mut self) {
        if let SplitLayout::Dual {
            primary, secondary, ..
        } = self
        {
            std::mem::swap(primary, secondary);
        }
    }

    pub fn set_ratio(&mut self, ratio: f32) {
        if let SplitLayout::Dual { ratio: r, .. } = self {
            *r = ratio.clamp(0.15, 0.85);
        }
    }

    pub fn adjust_ratio(&mut self, delta: f32) {
        if let SplitLayout::Dual { ratio, .. } = self {
            *ratio = (*ratio + delta).clamp(0.15, 0.85);
        }
    }
}
