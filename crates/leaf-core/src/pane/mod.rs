//! `Pane` state, content variants (Empty/Library/Document), and effective view derivation.

pub mod jumplist;
pub mod layout;
pub mod magnify;
pub mod projection;
pub mod split;
pub mod visual;

use serde::{Deserialize, Serialize};
use slotmap::SlotMap;

use crate::buffer::BufferId;
use crate::config::{PaneViewSettings, WindowOverrides};
use crate::library::LibraryState;

pub use jumplist::{JumpList, JumpTarget};
pub use layout::{
    ComputedLayout, LayoutMetrics, PositionedPage, PositionedRow, SpreadRow, SpreadSlot,
    anchor_from_scroll, build_spread_rows, build_spread_rows_cached, compute_layout_with_metrics,
    effective_display_scroll, quantize_zoom_bucket, row_index_for_page,
    zoom_around_cursor_with_metrics,
};
pub use magnify::{MagnifyLimits, MagnifyState};
pub use projection::{PaneProjection, map_norm_rect_through_crop};
pub use split::{SplitLayout, SplitMetrics, SplitSlot};

slotmap::new_key_type! {
    pub struct PaneId;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollMode {
    Continuous,
    Paged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpreadMode {
    Single,
    Dual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingDirection {
    Ltr,
    Rtl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderMode {
    None,
    Dark,
    Sepia,
}

impl ShaderMode {
    pub fn as_u32(self) -> u32 {
        match self {
            ShaderMode::None => 0,
            ShaderMode::Dark => 1,
            ShaderMode::Sepia => 2,
        }
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            ShaderMode::None => None,
            ShaderMode::Dark => Some("DARK"),
            ShaderMode::Sepia => Some("SEPIA"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomMode {
    FitWidth,
    FitPage,
    Manual(f32),
}

impl<'de> Deserialize<'de> for ZoomMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawZoom {
            Str(String),
            Num(f32),
            Obj { manual: f32 },
        }
        match RawZoom::deserialize(deserializer)? {
            RawZoom::Num(v) if v.is_finite() => Ok(Self::Manual(v.clamp(0.1, 10.0))),
            RawZoom::Obj { manual } if manual.is_finite() => {
                Ok(Self::Manual(manual.clamp(0.1, 10.0)))
            }
            RawZoom::Num(_) | RawZoom::Obj { .. } => Err(serde::de::Error::custom(
                "zoom_mode manual value must be finite",
            )),
            RawZoom::Str(s) => {
                let t = s.trim().to_ascii_lowercase();
                match t.as_str() {
                    "fit_width" | "fit-width" | "width" => Ok(Self::FitWidth),
                    "fit_page" | "fit-page" | "page" => Ok(Self::FitPage),
                    _ => {
                        if let Some(pct) = t.strip_suffix('%')
                            && let Ok(v) = pct.trim().parse::<f32>()
                            && v.is_finite()
                        {
                            Ok(Self::Manual((v / 100.0).clamp(0.1, 10.0)))
                        } else if let Ok(v) = t.parse::<f32>()
                            && v.is_finite()
                        {
                            Ok(Self::Manual(v.clamp(0.1, 10.0)))
                        } else {
                            Err(serde::de::Error::custom(format!("invalid zoom_mode: {s}")))
                        }
                    }
                }
            }
        }
    }
}

impl ZoomMode {
    pub fn format_status(self, effective_scale: f32) -> String {
        let pct = (effective_scale * 100.0).round() as u32;
        match self {
            ZoomMode::FitWidth => format!("FIT-W {pct}%"),
            ZoomMode::FitPage => format!("FIT-P {pct}%"),
            ZoomMode::Manual(_) => format!("{pct}%"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScrollAnchor {
    pub anchor_page: u32,
    pub norm_y: f32,
    pub norm_x: f32,
}

#[derive(Debug, Clone)]
pub enum PaneContent {
    Empty,
    Document(BufferId),
    Library(Box<LibraryState>),
}

#[derive(Debug, Clone)]
pub struct Pane {
    pub id: PaneId,
    pub content: PaneContent,
    pub buffer_id: Option<BufferId>,
    pub anchor: ScrollAnchor,
    pub active_page: u32,
    pub just_jumped: bool,
    pub base_view: PaneViewSettings,
    pub overrides: WindowOverrides,
    pub jumplist: JumpList,
    pub last_viewport: (f32, f32),
    /// Transient visual scroll residual for smooth scrolling in continuous mode (`displayed = target + smooth_offset`).
    pub smooth_offset_x: f32,
    pub smooth_offset_y: f32,
}

impl Pane {
    pub fn set_document(&mut self, buffer_id: BufferId) {
        self.buffer_id = Some(buffer_id);
        self.content = PaneContent::Document(buffer_id);
        tracing::debug!(pane_id = ?self.id, buffer_id = ?buffer_id, "pane set to document");
    }

    /// Take the library state out (leaving the pane Empty) so the
    /// engine can park it across a document switch.
    pub fn take_library(&mut self) -> Option<LibraryState> {
        if matches!(self.content, PaneContent::Library(_)) {
            tracing::trace!(pane_id = ?self.id, "taking library state from pane");
            match std::mem::replace(&mut self.content, PaneContent::Empty) {
                PaneContent::Library(b) => Some(*b),
                _ => None,
            }
        } else {
            None
        }
    }

    pub fn set_library(&mut self, state: LibraryState) {
        self.buffer_id = None;
        self.content = PaneContent::Library(Box::new(state));
        self.stop_smooth_scroll();
        tracing::debug!(pane_id = ?self.id, "pane set to library");
    }

    pub fn set_empty(&mut self) {
        self.buffer_id = None;
        self.content = PaneContent::Empty;
        self.stop_smooth_scroll();
        tracing::debug!(pane_id = ?self.id, "pane set to empty");
    }

    pub fn is_library(&self) -> bool {
        matches!(self.content, PaneContent::Library(_))
    }

    pub fn library(&self) -> Option<&LibraryState> {
        match &self.content {
            PaneContent::Library(state) => Some(state),
            _ => None,
        }
    }

    pub fn library_mut(&mut self) -> Option<&mut LibraryState> {
        match &mut self.content {
            PaneContent::Library(st) => Some(st),
            _ => None,
        }
    }

    pub fn effective_view(&self) -> PaneViewSettings {
        self.base_view.apply_overrides(self.overrides)
    }

    pub fn is_smooth_animating(&self) -> bool {
        let view = self.effective_view();
        view.smooth_scroll
            && view.scroll_mode == ScrollMode::Continuous
            && (self.smooth_offset_y.abs() > 0.4 || self.smooth_offset_x.abs() > 0.4)
    }

    pub fn step_smooth_scroll_with_speed(&mut self, dt_secs: f32, speed: f32) -> bool {
        let factor = (-speed.clamp(4.0, 120.0) * dt_secs.clamp(0.001, 0.05)).exp();
        self.smooth_offset_y *= factor;
        self.smooth_offset_x *= factor;
        if self.smooth_offset_y.abs() <= 0.4 {
            self.smooth_offset_y = 0.0;
        }
        if self.smooth_offset_x.abs() <= 0.4 {
            self.smooth_offset_x = 0.0;
        }
        self.is_smooth_animating()
    }

    pub fn stop_smooth_scroll(&mut self) {
        self.smooth_offset_x = 0.0;
        self.smooth_offset_y = 0.0;
    }
}

#[derive(Debug, Default)]
pub struct PaneIdAllocator {
    map: SlotMap<PaneId, ()>,
}

impl PaneIdAllocator {
    pub fn alloc(&mut self) -> PaneId {
        self.map.insert(())
    }

    pub fn free(&mut self, id: PaneId) {
        self.map.remove(id);
    }
}
