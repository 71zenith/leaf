//! What can capture input, and in which order it unwinds.
//!
//! `leaf` has three kinds of input owner: exactly one **exclusive
//! surface** (document, welcome, library, or a document submode such
//! as visual or magnify), at most one **picker**, and at most one
//! **float**. They are not peers — the picker sits above a float,
//! and both sit above the exclusive surface — so the ordering lives
//! here as one ladder rather than as a `mode` field kept in step
//! with the payloads by hand.
//!
//! This module holds policy only. `Surfaces` is a snapshot of facts
//! (`AppState::surfaces`), so every ladder decision is a pure
//! function that a test can drive without a window, a worker pool,
//! or a document.

use super::{AppState, InputMode};
use crate::float::{FloatPayload, FloatTier};
use crate::keymap::OverlayTier;
use crate::pane::PaneContent;

/// Which content the focused pane holds. Part of the exclusive
/// surface's identity: an empty pane is the welcome surface, a
/// library pane is the library surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneKind {
    Empty,
    Library,
    Document,
}

/// The register prompt `m` / `'` opened, waiting for its register
/// key. Carries no other state, but it is what makes the surface
/// exclusive, so it cannot be inferred from the document alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkPending {
    Set,
    Jump,
}

/// The one input owner below the picker and the float.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exclusive {
    Visual,
    Magnify,
    RegionSelect,
    LinkHints,
    Mark(MarkPending),
    Library,
    Welcome,
    Document,
}

impl Exclusive {
    /// Submodes unwind with `Esc`; the three pane kinds do not.
    pub fn is_submode(self) -> bool {
        !matches!(
            self,
            Exclusive::Library | Exclusive::Welcome | Exclusive::Document
        )
    }

    pub fn mode(self) -> InputMode {
        match self {
            Exclusive::Visual => InputMode::Visual,
            Exclusive::Magnify => InputMode::Magnify,
            Exclusive::RegionSelect => InputMode::RegionSelect,
            Exclusive::LinkHints => InputMode::LinkHints,
            Exclusive::Mark(MarkPending::Set) => InputMode::MarkSet,
            Exclusive::Mark(MarkPending::Jump) => InputMode::MarkJump,
            Exclusive::Library => InputMode::Library,
            Exclusive::Welcome => InputMode::Welcome,
            Exclusive::Document => InputMode::Normal,
        }
    }
}

/// The float's contribution to the ladder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatFacts {
    pub tier: FloatTier,
    /// A dictionary card takes pointer focus whenever the pointer
    /// rests on it, even at hover tier.
    pub is_dict: bool,
    pub pointer_over_card: bool,
    pub dismiss_on_unhandled: bool,
}

/// Which of the four unwinding stages `Esc` should take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscPlan {
    ClosePicker,
    CloseFloat,
    CancelChord,
    ExitSubmode,
    ClearSelectionOrSearch,
    None,
}

/// A snapshot of what can capture input right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Surfaces {
    pub pane: PaneKind,
    pub visual: bool,
    pub magnify: bool,
    pub region_select: bool,
    pub link_hints: bool,
    pub mark: Option<MarkPending>,
    pub picker: bool,
    pub float: Option<FloatFacts>,
}

impl Surfaces {
    /// The exclusive surface. Two submodes cannot be active at once;
    /// if they ever are, the order below decides which one wins, so
    /// the mapping stays total instead of depending on call order.
    pub fn exclusive(&self) -> Exclusive {
        if self.visual {
            Exclusive::Visual
        } else if self.magnify {
            Exclusive::Magnify
        } else if self.region_select {
            Exclusive::RegionSelect
        } else if self.link_hints {
            Exclusive::LinkHints
        } else if let Some(mark) = self.mark {
            Exclusive::Mark(mark)
        } else {
            match self.pane {
                PaneKind::Empty => Exclusive::Welcome,
                PaneKind::Library => Exclusive::Library,
                PaneKind::Document => Exclusive::Document,
            }
        }
    }

    pub fn mode(&self) -> InputMode {
        self.exclusive().mode()
    }

    /// Who consumes a key press. Mirrors the tiers `OverlayTier`
    /// names: picker, region select, focused float, then the
    /// exclusive surface.
    pub fn tier(&self) -> OverlayTier {
        if self.picker {
            return OverlayTier::ModalPicker;
        }
        if self.region_select {
            return OverlayTier::ModalRegionSelect;
        }
        if let Some(float) = self.float
            && (float.tier == FloatTier::Tier3Focused || (float.is_dict && float.pointer_over_card))
        {
            return OverlayTier::FocusedFloat {
                dismiss_on_unhandled: float.dismiss_on_unhandled,
            };
        }
        OverlayTier::None
    }

    /// The `Esc` ladder, in the order `AGENTS.md` states: picker,
    /// focused float, pending chord, document submode, then
    /// search/selection. A focused float closes at step two even
    /// when nothing else is open — that is why it cannot be folded
    /// into the exclusive surface.
    pub fn escape_plan(&self, has_chord: bool, has_selection_or_search: bool) -> EscPlan {
        if self.picker {
            return EscPlan::ClosePicker;
        }
        if matches!(self.tier(), OverlayTier::FocusedFloat { .. }) {
            return EscPlan::CloseFloat;
        }
        if has_chord {
            return EscPlan::CancelChord;
        }
        if self.exclusive().is_submode() {
            return EscPlan::ExitSubmode;
        }
        if has_selection_or_search {
            return EscPlan::ClearSelectionOrSearch;
        }
        EscPlan::None
    }
}

/// The projection from `AppState`'s fields to the facts the ladder
/// needs. Reading the ladder never touches the payloads themselves.
impl AppState {
    pub fn surfaces(&self) -> Surfaces {
        let pane = match &self.active_pane().content {
            PaneContent::Empty => PaneKind::Empty,
            PaneContent::Library(_) => PaneKind::Library,
            PaneContent::Document(_) => PaneKind::Document,
        };
        Surfaces {
            pane,
            visual: self.visual.is_some(),
            magnify: self.magnify.is_some(),
            region_select: self.region_select.is_some(),
            link_hints: self.link_hints.is_some(),
            mark: self.mark,
            picker: self.picker.is_some(),
            float: self.float.as_ref().map(|float| FloatFacts {
                tier: float.tier,
                is_dict: matches!(float.payload, FloatPayload::Dictionary { .. }),
                pointer_over_card: float.pointer_over_card,
                dismiss_on_unhandled: float.dismiss_on_unhandled(),
            }),
        }
    }

    /// Apply the `Esc` ladder, one step per press.
    ///
    /// The plan and its execution live here so the UI cannot drift
    /// from it: before this, the engine returned "clear the search or
    /// selection" and `leaf-ui` closed a focused float instead.
    pub fn escape(&mut self) {
        if self.input_router.ime_preedit_active {
            return;
        }
        let plan = self.surfaces().escape_plan(
            self.input_router.resolver.is_pending(),
            self.input_router.has_search_or_selection,
        );
        match plan {
            EscPlan::ClosePicker => {
                self.input_router.resolver.clear();
                self.close_picker_and_restore();
            }
            EscPlan::CloseFloat => self.close_float(),
            EscPlan::CancelChord => {
                self.input_router.resolver.clear();
            }
            EscPlan::ExitSubmode => self.exit_submode_to_base(),
            EscPlan::ClearSelectionOrSearch => self.clear_search_and_selection(),
            EscPlan::None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document() -> Surfaces {
        Surfaces {
            pane: PaneKind::Document,
            visual: false,
            magnify: false,
            region_select: false,
            link_hints: false,
            mark: None,
            picker: false,
            float: None,
        }
    }

    fn focused_float() -> FloatFacts {
        FloatFacts {
            tier: FloatTier::Tier3Focused,
            is_dict: false,
            pointer_over_card: false,
            dismiss_on_unhandled: true,
        }
    }

    #[test]
    fn pane_kind_decides_the_base_mode() {
        assert_eq!(document().mode(), InputMode::Normal);
        let mut welcome = document();
        welcome.pane = PaneKind::Empty;
        assert_eq!(welcome.mode(), InputMode::Welcome);
        let mut library = document();
        library.pane = PaneKind::Library;
        assert_eq!(library.mode(), InputMode::Library);
    }

    #[test]
    fn submodes_own_the_mode_over_pane_content() {
        let mut surfaces = document();
        surfaces.pane = PaneKind::Library;
        surfaces.visual = true;
        assert_eq!(surfaces.mode(), InputMode::Visual);
        surfaces.visual = false;
        surfaces.mark = Some(MarkPending::Set);
        assert_eq!(surfaces.mode(), InputMode::MarkSet);
        surfaces.mark = Some(MarkPending::Jump);
        assert_eq!(surfaces.mode(), InputMode::MarkJump);
    }

    #[test]
    fn exclusive_precedence_is_total_when_two_submodes_leak() {
        let mut surfaces = document();
        surfaces.visual = true;
        surfaces.magnify = true;
        assert_eq!(surfaces.exclusive(), Exclusive::Visual);
    }

    #[test]
    fn tier_orders_picker_above_region_above_float() {
        let mut surfaces = document();
        assert_eq!(surfaces.tier(), OverlayTier::None);

        surfaces.float = Some(focused_float());
        assert!(matches!(
            surfaces.tier(),
            OverlayTier::FocusedFloat {
                dismiss_on_unhandled: true
            }
        ));

        surfaces.region_select = true;
        assert_eq!(surfaces.tier(), OverlayTier::ModalRegionSelect);

        surfaces.picker = true;
        assert_eq!(surfaces.tier(), OverlayTier::ModalPicker);
    }

    #[test]
    fn dict_card_takes_pointer_focus_at_hover_tier() {
        let mut surfaces = document();
        surfaces.float = Some(FloatFacts {
            tier: FloatTier::Tier1Hover,
            is_dict: true,
            pointer_over_card: true,
            dismiss_on_unhandled: true,
        });
        assert!(matches!(surfaces.tier(), OverlayTier::FocusedFloat { .. }));
        surfaces.float = Some(FloatFacts {
            is_dict: true,
            pointer_over_card: false,
            ..focused_float()
        });
        assert!(matches!(surfaces.tier(), OverlayTier::FocusedFloat { .. }));
    }

    #[test]
    fn escape_unwinds_in_the_documented_order() {
        let mut surfaces = document();
        surfaces.picker = true;
        surfaces.float = Some(focused_float());
        surfaces.visual = true;
        assert_eq!(surfaces.escape_plan(true, true), EscPlan::ClosePicker);

        surfaces.picker = false;
        assert_eq!(surfaces.escape_plan(true, true), EscPlan::CloseFloat);

        surfaces.float = None;
        assert_eq!(surfaces.escape_plan(true, true), EscPlan::CancelChord);

        assert_eq!(surfaces.escape_plan(false, true), EscPlan::ExitSubmode);

        surfaces.visual = false;
        assert_eq!(
            surfaces.escape_plan(false, true),
            EscPlan::ClearSelectionOrSearch
        );
        assert_eq!(surfaces.escape_plan(false, false), EscPlan::None);
    }

    #[test]
    fn pane_surfaces_do_not_unwind_as_submodes() {
        let mut surfaces = document();
        surfaces.pane = PaneKind::Library;
        assert_eq!(
            surfaces.escape_plan(false, true),
            EscPlan::ClearSelectionOrSearch
        );
        assert_eq!(surfaces.escape_plan(false, false), EscPlan::None);
    }
}
