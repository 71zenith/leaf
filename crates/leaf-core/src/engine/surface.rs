//! What can capture input, and in which order it unwinds.
//!
//! Exactly one exclusive surface (document, welcome, library, or a document
//! submode), at most one picker, and at most one float; they are ordered here
//! as one ladder rather than a `mode` field kept in step with payloads.
//!
//! Policy only: `Surfaces` is a snapshot of facts, so ladder decisions are pure
//! functions a test can drive without a window, worker pool, or document.

use super::{AppState, InputMode};
use crate::buffer::{BufferId, ReloadEpoch};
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
    pub has_search_or_selection: bool,
}

/// Why surface-owned overlays/submodes are being invalidated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SurfaceInvalidation {
    EscapeSubmode,
    ActivePaneChanged,
    PickerOpened,
    BufferReloaded {
        buffer_id: BufferId,
        new_epoch: ReloadEpoch,
    },
    BufferClosed {
        buffer_id: BufferId,
    },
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

    /// Whether the settings menu float may open on top of the current ladder.
    pub fn can_open_settings_menu(&self) -> bool {
        if self.picker || self.exclusive().is_submode() {
            return false;
        }
        !self
            .float
            .is_some_and(|f| f.tier == FloatTier::Focused && !f.dismiss_on_unhandled)
    }

    /// The `Esc` ladder: picker, focused float, pending chord, document submode,
    /// then search/selection. A focused float closes at step two even when nothing
    /// else is open, so it cannot fold into the exclusive surface.
    pub fn escape_plan(&self, has_chord: bool) -> EscPlan {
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
        if self.has_search_or_selection {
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
        let lib_filter_active = self
            .active_pane()
            .library()
            .is_some_and(|l| !l.filter_query.is_empty());
        let has_search_or_selection = self.sel_vis.selection.is_some()
            || self
                .sel_vis
                .visual
                .as_ref()
                .is_some_and(|v| v.has_selection())
            || !self.search.state.query.trim().is_empty()
            || lib_filter_active;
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
            has_search_or_selection,
        }
    }

    /// Single owner for invalidating surface-owned submodes and floats across
    /// escape, pane switch, picker open, buffer reload, and buffer close.
    pub(super) fn invalidate_surfaces(&mut self, reason: SurfaceInvalidation) {
        match reason {
            SurfaceInvalidation::EscapeSubmode => {
                let prev_mode = self.mode();
                if prev_mode == InputMode::Visual
                    && let Some(vis) = &mut self.sel_vis.visual
                    && (vis.yank_pending
                        || vis.pending_find.is_some()
                        || vis.pending_g
                        || vis.pending_obj_around.is_some()
                        || vis.pending_mark.is_some()
                        || vis.count.is_some())
                {
                    vis.yank_pending = false;
                    vis.count = None;
                    vis.pending_find = None;
                    vis.pending_obj_around = None;
                    vis.pending_mark = None;
                    vis.pending_g = false;
                    return;
                }
                self.cmd.input_router.resolver.clear();
                self.clear_pointer_drag_state();
                if self.sel_vis.visual.is_some() {
                    self.save_visual_last();
                }
                self.sel_vis.visual = None;
                self.overlays.magnify = None;
                if self.overlays.region_select.take().is_some() {
                    self.pipe.region_output_override = None;
                }
                self.overlays.link_hints = None;
                self.overlays.page_map = None;
                self.overlays.mark = None;
                self.invalidate_surfaces(SurfaceInvalidation::ActivePaneChanged);
                let next_mode = self.mode();
                if prev_mode != next_mode {
                    tracing::debug!(?prev_mode, ?next_mode, "exited submode to base");
                }
            }
            SurfaceInvalidation::ActivePaneChanged => {
                let pane_kind = match &self.active_pane().content {
                    PaneContent::Empty => PaneKind::Empty,
                    PaneContent::Library(_) => PaneKind::Library,
                    PaneContent::Document(_) => PaneKind::Document,
                };
                if pane_kind == PaneKind::Document {
                    let stale = self
                        .sel_vis
                        .visual
                        .as_ref()
                        .is_some_and(|v| Some(v.buffer_id) != self.active_pane().buffer_id);
                    if stale {
                        self.sel_vis.visual = None;
                    }
                } else {
                    self.overlays.magnify = None;
                    if self.overlays.region_select.take().is_some() {
                        self.pipe.region_output_override = None;
                    }
                    self.overlays.link_hints = None;
                    self.overlays.page_map = None;
                    self.overlays.mark = None;
                    self.sel_vis.visual = None;
                }
                // Submodes anchored to another pane are invisible but still swallow keys: drop them.
                let active_id = self.active_pane().id;
                let active_buf = self.active_pane().buffer_id;
                self.overlays.link_hints.take_if(|h| h.pane_id != active_id);
                self.overlays
                    .page_map
                    .take_if(|m| m.pane_id != active_id || Some(m.buffer_id) != active_buf);
                if self
                    .overlays
                    .region_select
                    .take_if(|r| r.pane_id != active_id)
                    .is_some()
                {
                    self.pipe.region_output_override = None;
                }
                self.overlays.float.take_if(|f| f.pane_id != active_id);
            }
            SurfaceInvalidation::PickerOpened => {
                // Mouse openers can arrive from Visual/LinkHints/etc, where the keyboard
                // router cannot open pickers: clear pendings, then unwind fully.
                self.clear_visual_pendings();
                self.cmd.input_router.resolver.clear();
                if self.surfaces().exclusive().is_submode() {
                    self.invalidate_surfaces(SurfaceInvalidation::EscapeSubmode);
                }
            }
            SurfaceInvalidation::BufferReloaded {
                buffer_id,
                new_epoch,
            } => {
                self.sel_vis.visual.take_if(|v| v.buffer_id == buffer_id);
                self.sel_vis
                    .visual_last
                    .take_if(|v| v.buffer_id == buffer_id);
                self.overlays.page_map.take_if(|m| m.buffer_id == buffer_id);
                self.overlays.link_hints.take_if(|h| {
                    h.items.first().is_some_and(|i| {
                        i.version.buffer_id == buffer_id && i.version.epoch != new_epoch
                    })
                });
                if self.overlays.float.as_ref().is_some_and(|f| {
                    (matches!(f.payload, FloatPayload::Dictionary { .. })
                        && self.layout.pane_by_id(f.pane_id).and_then(|p| p.buffer_id)
                            == Some(buffer_id))
                        || matches!(f.payload, FloatPayload::PdfLinkPeek { buffer_id: b, .. } if b == buffer_id)
                }) {
                    self.overlays.float = None;
                }
            }
            SurfaceInvalidation::BufferClosed { buffer_id } => {
                self.sel_vis.visual.take_if(|v| v.buffer_id == buffer_id);
                self.overlays.page_map.take_if(|m| m.buffer_id == buffer_id);
                self.overlays.link_hints.take_if(|h| {
                    h.items
                        .first()
                        .is_some_and(|i| i.version.buffer_id == buffer_id)
                });
                if self.overlays.float.as_ref().is_some_and(|f| {
                    self.layout.pane_by_id(f.pane_id).and_then(|p| p.buffer_id) == Some(buffer_id)
                        || matches!(f.payload, FloatPayload::PdfLinkPeek { buffer_id: b, .. } if b == buffer_id)
                }) {
                    self.overlays.float = None;
                }
            }
        }
    }

    pub fn exit_submode_to_base(&mut self) {
        self.invalidate_surfaces(SurfaceInvalidation::EscapeSubmode);
    }

    /// Drop input owners that no longer belong to the focused pane. Mode derives
    /// from what remains, so nothing here assigns it.
    pub fn sync_mode_for_active_pane(&mut self) {
        self.invalidate_surfaces(SurfaceInvalidation::ActivePaneChanged);
    }

    /// Apply the `Esc` ladder, one step per press. Plan and execution live
    /// together so the UI cannot drift from it.
    pub fn escape(&mut self) {
        if self.cmd.input_router.ime_preedit_active {
            return;
        }
        let plan = self
            .surfaces()
            .escape_plan(self.cmd.input_router.resolver.is_pending());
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
            has_search_or_selection: false,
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
        surfaces.has_search_or_selection = true;
        assert_eq!(surfaces.escape_plan(true), EscPlan::ClosePicker);

        surfaces.picker = false;
        assert_eq!(surfaces.escape_plan(true), EscPlan::CloseFloat);

        surfaces.float = None;
        assert_eq!(surfaces.escape_plan(true), EscPlan::CancelChord);

        assert_eq!(surfaces.escape_plan(false), EscPlan::ExitSubmode);

        surfaces.visual = false;
        assert_eq!(surfaces.escape_plan(false), EscPlan::ClearSelectionOrSearch);
        surfaces.has_search_or_selection = false;
        assert_eq!(surfaces.escape_plan(false), EscPlan::None);
    }

    #[test]
    fn pane_surfaces_do_not_unwind_as_submodes() {
        let mut surfaces = document();
        surfaces.pane = PaneKind::Library;
        surfaces.has_search_or_selection = true;
        assert_eq!(surfaces.escape_plan(false), EscPlan::ClearSelectionOrSearch);
        surfaces.has_search_or_selection = false;
        assert_eq!(surfaces.escape_plan(false), EscPlan::None);
    }

    #[test]
    fn settings_menu_respects_picker_submodes_and_sticky_floats() {
        let mut surfaces = document();
        assert!(surfaces.can_open_settings_menu());

        surfaces.picker = true;
        assert!(!surfaces.can_open_settings_menu());
        surfaces.picker = false;

        surfaces.visual = true;
        assert!(!surfaces.can_open_settings_menu());
        surfaces.visual = false;

        surfaces.float = Some(FloatFacts {
            dismiss_on_unhandled: false,
            ..focused_float()
        });
        assert!(!surfaces.can_open_settings_menu());

        surfaces.float = Some(focused_float());
        assert!(surfaces.can_open_settings_menu());
    }
}
