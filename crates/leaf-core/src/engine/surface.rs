//! What can capture input, and in which order it unwinds.
//!
//! Exactly one exclusive surface (document, welcome, library, or a document
//! submode), at most one picker, and at most one float; they are ordered here
//! as one ladder rather than a `mode` field kept in step with payloads.
//!
//! Policy only: `Surfaces` is a snapshot of facts, so ladder decisions are pure
//! functions a test can drive without a window, worker pool, or document.

use super::{AppState, InputMode};
use crate::float::{FloatPayload, FloatTier};
use crate::keymap::OverlayTier;
use crate::pane::PaneContent;

/// Which content the focused pane holds; part of the exclusive surface's
/// identity (empty is welcome, library is library).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneKind {
    Empty,
    Library,
    Document,
}

/// The register prompt `m` / `'` opened, waiting for its register key. It makes
/// the surface exclusive, so it cannot be inferred from the document alone.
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
    PageMap,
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
            Exclusive::PageMap => InputMode::PageMap,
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
    pub page_map: bool,
    pub mark: Option<MarkPending>,
    pub picker: bool,
    pub float: Option<FloatFacts>,
}

impl Surfaces {
    /// The exclusive surface. Two submodes cannot both be active; if they are, the
    /// order below decides so the mapping stays total, not call-order dependent.
    pub fn exclusive(&self) -> Exclusive {
        if self.visual {
            Exclusive::Visual
        } else if self.magnify {
            Exclusive::Magnify
        } else if self.region_select {
            Exclusive::RegionSelect
        } else if self.link_hints {
            Exclusive::LinkHints
        } else if self.page_map {
            Exclusive::PageMap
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

    /// Who consumes a key press, mirroring `OverlayTier`: picker, region select,
    /// focused float, then the exclusive surface.
    pub fn tier(&self) -> OverlayTier {
        if self.picker {
            return OverlayTier::ModalPicker;
        }
        if self.region_select {
            return OverlayTier::ModalRegionSelect;
        }
        if let Some(float) = self.float
            && (float.tier == FloatTier::Focused || (float.is_dict && float.pointer_over_card))
        {
            return OverlayTier::FocusedFloat {
                dismiss_on_unhandled: float.dismiss_on_unhandled,
            };
        }
        OverlayTier::None
    }

    /// The `Esc` ladder: picker, focused float, pending chord, document submode,
    /// then search/selection. A focused float closes at step two even when nothing
    /// else is open, so it cannot fold into the exclusive surface.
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

/// Projects `AppState` fields into the facts the ladder needs; reading the
/// ladder never touches the payloads themselves.
impl AppState {
    pub fn surfaces(&self) -> Surfaces {
        let pane = match &self.active_pane().content {
            PaneContent::Empty => PaneKind::Empty,
            PaneContent::Library(_) => PaneKind::Library,
            PaneContent::Document(_) => PaneKind::Document,
        };
        Surfaces {
            pane,
            visual: self.sel_vis.visual.is_some(),
            magnify: self.overlays.magnify.is_some(),
            region_select: self.overlays.region_select.is_some(),
            link_hints: self.overlays.link_hints.is_some(),
            page_map: self.overlays.page_map.is_some(),
            mark: self.overlays.mark,
            picker: self.overlays.picker.is_some(),
            float: self.overlays.float.as_ref().map(|float| FloatFacts {
                tier: float.tier,
                is_dict: matches!(float.payload, FloatPayload::Dictionary { .. }),
                pointer_over_card: float.pointer_over_card,
                dismiss_on_unhandled: float.dismiss_on_unhandled(),
            }),
        }
    }

    /// Apply the `Esc` ladder, one step per press. Plan and execution live
    /// together so the UI cannot drift from it.
    pub fn escape(&mut self) {
        if self.cmd.input_router.ime_preedit_active {
            return;
        }
        let plan = self.surfaces().escape_plan(
            self.cmd.input_router.resolver.is_pending(),
            self.cmd.input_router.has_search_or_selection,
        );
        tracing::trace!(?plan, "escape dispatched");
        match plan {
            EscPlan::ClosePicker => {
                self.cmd.input_router.resolver.clear();
                self.close_picker_and_restore();
            }
            EscPlan::CloseFloat => self.close_float(),
            EscPlan::CancelChord => {
                self.cmd.input_router.resolver.clear();
            }
            EscPlan::ExitSubmode => self.exit_submode_to_base(),
            EscPlan::ClearSelectionOrSearch => self.clear_search_and_selection(),
            EscPlan::None => {
                if self.flags.auto_scroll {
                    self.stop_auto_scroll();
                    self.toast_info("Auto-scroll", "OFF");
                }
            }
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
            page_map: false,
            mark: None,
            picker: false,
            float: None,
        }
    }

    fn focused_float() -> FloatFacts {
        FloatFacts {
            tier: FloatTier::Focused,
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
            tier: FloatTier::Hover,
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
