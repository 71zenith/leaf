mod pipeline;

pub use pipeline::ViewportPrimitive;

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use iced::Rectangle;
use iced::mouse;
use iced::widget::shader;

use leaf_core::config::RgbColor;
use leaf_core::pane::{PaneId, ShaderMode};
use leaf_core::render::TileId;

static NEXT_PRIMITIVE_ID: AtomicU64 = AtomicU64::new(1);

// Panes whose current press began unfocused, keyed by pane. Kept outside widget
// Tree state because the Tree node can be recreated between press and release.
thread_local! {
    static UNFOCUSED_PANE_PRESSES: RefCell<HashSet<PaneId>> = RefCell::new(HashSet::new());
}

fn mark_unfocused_press(pane_id: PaneId) {
    UNFOCUSED_PANE_PRESSES.with(|presses| {
        presses.borrow_mut().insert(pane_id);
    });
}

fn take_unfocused_press(pane_id: PaneId) -> bool {
    UNFOCUSED_PANE_PRESSES.with(|presses| presses.borrow_mut().remove(&pane_id))
}

#[derive(Debug, Clone)]
pub struct PendingTextureUpload {
    pub tile_id: TileId,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

/// Ordered GPU-side operations, replayed in enqueue order: draining evictions
/// before uploads would resurrect CPU-evicted tiles (permanent VRAM leak).
#[derive(Debug, Default)]
pub struct GpuSyncQueue {
    pub ops: Vec<GpuSyncOp>,
}

#[derive(Debug)]
pub enum GpuSyncOp {
    Upload(PendingTextureUpload),
    Evict(TileId),
    ClearAll,
}

pub type SharedGpuSync = Arc<Mutex<GpuSyncQueue>>;

#[derive(Debug, Clone)]
pub struct DrawPageQuad {
    pub tile_id: Option<TileId>,
    /// Logical coordinates relative to the Shader widget's top-left corner.
    pub rect: Rectangle,
    pub uv_rect: [f32; 4],
    pub shader_mode: ShaderMode,
    pub skip_placeholder: bool,
}

#[derive(Debug, Clone)]
pub struct DrawSolidRect {
    /// Logical coordinates relative to the Shader widget's top-left corner.
    pub rect: Rectangle,
    pub color: [f32; 4],
    pub border_color: Option<[f32; 4]>,
}

#[derive(Debug, Clone)]
pub enum ViewportInteraction {
    FocusPane(PaneId),
    PointerMoved {
        pane_id: PaneId,
        pos: (f32, f32),
    },
    /// Cursor entered this unfocused pane: the previously focused pane's hover must
    /// clear because unfocused panes receive no PointerMoved.
    PointerLeft,
    PointerDown {
        pane_id: PaneId,
        pos: (f32, f32),
    },
    PointerUp {
        pane_id: PaneId,
        pos: (f32, f32),
    },
    RightClick {
        pane_id: PaneId,
        pos: (f32, f32),
    },
    MiddleClick {
        pane_id: PaneId,
        pos: (f32, f32),
    },
    WheelScroll {
        pane_id: PaneId,
        dx: f32,
        dy: f32,
    },
    WheelZoom {
        pane_id: PaneId,
        factor: f32,
        cursor_pane_pos: (f32, f32),
    },
}

#[derive(Debug, Clone)]
pub struct ViewportProgram<M> {
    pub pane_id: PaneId,
    pub interactive: bool,
    pub is_focused: bool,
    pub over_link: bool,
    pub is_region_select: bool,
    pub void_color: RgbColor,
    pub dark_paper: RgbColor,
    pub dark_ink: RgbColor,
    pub sepia_paper: RgbColor,
    pub sepia_ink: RgbColor,
    pub wheel_scroll_px: f32,
    pub wheel_zoom_step: f32,
    pub pages: Vec<DrawPageQuad>,
    pub frame_rects: Vec<DrawSolidRect>,
    pub overlay_rects: Vec<DrawSolidRect>,
    pub gpu_sync: SharedGpuSync,
    pub modifiers: iced::keyboard::Modifiers,
    pub on_interaction: fn(ViewportInteraction) -> M,
}

impl<M> ViewportProgram<M> {
    /// Build a non-interactive program pre-populated with palette shader colors.
    pub fn from_palette(
        pane_id: PaneId,
        palette: &leaf_core::config::ThemePalette,
        void_color: RgbColor,
        gpu_sync: SharedGpuSync,
        modifiers: iced::keyboard::Modifiers,
        on_interaction: fn(ViewportInteraction) -> M,
    ) -> Self {
        Self {
            pane_id,
            interactive: false,
            is_focused: false,
            over_link: false,
            is_region_select: false,
            void_color,
            dark_paper: palette.dark_paper,
            dark_ink: palette.base05,
            sepia_paper: palette.sepia_paper,
            sepia_ink: palette.sepia_ink,
            wheel_scroll_px: 0.0,
            wheel_zoom_step: 0.0,
            pages: Vec::new(),
            frame_rects: Vec::new(),
            overlay_rects: Vec::new(),
            gpu_sync,
            modifiers,
            on_interaction,
        }
    }
}

#[derive(Debug, Default)]
pub struct ViewportState {
    /// Current press began on this unfocused pane (focus-only click), so its release
    /// must not fire pane actions even though focus has flipped by then.
    pub pointer_down_unfocused: bool,
    /// PointerLeft already reported for this entry into an unfocused pane, avoiding
    /// a clear-hover and grace-timer spawn per mouse-move event.
    pub left_reported: bool,
}

impl<M: 'static> shader::Program<M> for ViewportProgram<M> {
    type State = ViewportState;
    type Primitive = ViewportPrimitive;

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if !self.interactive || !cursor.is_over(bounds) || !self.is_focused {
            return mouse::Interaction::None;
        }
        if self.is_region_select {
            mouse::Interaction::Crosshair
        } else if self.over_link {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }

    fn update(
        &self,
        state: &mut Self::State,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<shader::Action<M>> {
        if !self.interactive {
            return None;
        }
        match event {
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    if !self.is_focused {
                        // Clicking an unfocused pane only focuses it; remember the press so the
                        // release (by then focus has flipped) is swallowed below.
                        tracing::trace!(
                            pane_id = ?self.pane_id,
                            "focus-gating left click on unfocused pane"
                        );
                        state.pointer_down_unfocused = true;
                        mark_unfocused_press(self.pane_id);
                        return Some(
                            shader::Action::publish((self.on_interaction)(
                                ViewportInteraction::FocusPane(self.pane_id),
                            ))
                            .and_capture(),
                        );
                    }
                    state.pointer_down_unfocused = false;
                    let _ = take_unfocused_press(self.pane_id);
                    return Some(
                        shader::Action::publish((self.on_interaction)(
                            ViewportInteraction::PointerDown {
                                pane_id: self.pane_id,
                                pos: (pos.x, pos.y),
                            },
                        ))
                        .and_capture(),
                    );
                }
            }
            iced::Event::Mouse(mouse::Event::ButtonPressed(
                btn @ (mouse::Button::Right | mouse::Button::Middle),
            )) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    if !self.is_focused {
                        tracing::trace!(
                            pane_id = ?self.pane_id,
                            ?btn,
                            "focus-gating click on unfocused pane"
                        );
                        return Some(
                            shader::Action::publish((self.on_interaction)(
                                ViewportInteraction::FocusPane(self.pane_id),
                            ))
                            .and_capture(),
                        );
                    }
                    let interaction = if *btn == mouse::Button::Right {
                        ViewportInteraction::RightClick {
                            pane_id: self.pane_id,
                            pos: (pos.x, pos.y),
                        }
                    } else {
                        ViewportInteraction::MiddleClick {
                            pane_id: self.pane_id,
                            pos: (pos.x, pos.y),
                        }
                    };
                    return Some(
                        shader::Action::publish((self.on_interaction)(interaction)).and_capture(),
                    );
                }
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if self.is_focused
                    && let Some(pos) = cursor.position_in(bounds)
                {
                    state.left_reported = false;
                    return Some(shader::Action::publish((self.on_interaction)(
                        ViewportInteraction::PointerMoved {
                            pane_id: self.pane_id,
                            pos: (pos.x, pos.y),
                        },
                    )));
                }
                if !self.is_focused && !state.left_reported && cursor.position_in(bounds).is_some()
                {
                    // Entering an unfocused pane: the previously focused pane's hover must clear.
                    state.left_reported = true;
                    return Some(shader::Action::publish((self.on_interaction)(
                        ViewportInteraction::PointerLeft,
                    )));
                }
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                // Clear BOTH flags on release (out-of-bounds too) so a stale press cannot leak
                // into a later cross-pane drag; the thread-local record survives Tree recreation.
                let had_local = std::mem::take(&mut state.pointer_down_unfocused);
                let had_tl = take_unfocused_press(self.pane_id);
                if (had_local || had_tl) && cursor.position_in(bounds).is_some() {
                    // Focus-only click: consume the release so no link/selection action fires.
                    return Some(shader::Action::capture());
                }
                if self.is_focused
                    && let Some(pos) = cursor.position_in(bounds)
                {
                    return Some(
                        shader::Action::publish((self.on_interaction)(
                            ViewportInteraction::PointerUp {
                                pane_id: self.pane_id,
                                pos: (pos.x, pos.y),
                            },
                        ))
                        .and_capture(),
                    );
                }
            }
            iced::Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    if !self.is_focused {
                        // Focus gate: first wheel tick on an unfocused pane only focuses it.
                        tracing::trace!(
                            pane_id = ?self.pane_id,
                            "focus-gating wheel scroll on unfocused pane"
                        );
                        return Some(
                            shader::Action::publish((self.on_interaction)(
                                ViewportInteraction::FocusPane(self.pane_id),
                            ))
                            .and_capture(),
                        );
                    }
                    let step = self.wheel_scroll_px.max(1.0);
                    let (dx, dy) = match *delta {
                        mouse::ScrollDelta::Lines { x, y } => (-x * step, -y * step),
                        mouse::ScrollDelta::Pixels { x, y } => (-x, -y),
                    };
                    if self.modifiers.control() || self.modifiers.command() {
                        let zoom_mul = self.wheel_zoom_step.max(1.01);
                        let factor: f32 = match *delta {
                            mouse::ScrollDelta::Lines { y, .. } => {
                                if y > 0.0 {
                                    zoom_mul
                                } else if y < 0.0 {
                                    1.0 / zoom_mul
                                } else {
                                    1.0
                                }
                            }
                            mouse::ScrollDelta::Pixels { y, .. } => {
                                // Scale touchpad pixel deltas proportionally so micro-events
                                // don't trigger exponential `zoom_mul^N` jumps.
                                let norm = (y / step).clamp(-1.0, 1.0);
                                zoom_mul.powf(norm)
                            }
                        };
                        if (factor - 1.0).abs() > 1e-4 {
                            tracing::trace!(
                                pane_id = ?self.pane_id,
                                factor,
                                x = pos.x,
                                y = pos.y,
                                "viewport wheel zoom"
                            );
                            return Some(
                                shader::Action::publish((self.on_interaction)(
                                    ViewportInteraction::WheelZoom {
                                        pane_id: self.pane_id,
                                        factor,
                                        cursor_pane_pos: (pos.x, pos.y),
                                    },
                                ))
                                .and_capture(),
                            );
                        }
                    } else {
                        return Some(
                            shader::Action::publish((self.on_interaction)(
                                ViewportInteraction::WheelScroll {
                                    pane_id: self.pane_id,
                                    dx,
                                    dy,
                                },
                            ))
                            .and_capture(),
                        );
                    }
                }
            }
            _ => {}
        }
        None
    }

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: mouse::Cursor,
        _bounds: Rectangle,
    ) -> Self::Primitive {
        ViewportPrimitive {
            primitive_id: NEXT_PRIMITIVE_ID.fetch_add(1, Ordering::Relaxed),
            void_color: self.void_color,
            dark_paper: self.dark_paper,
            dark_ink: self.dark_ink,
            sepia_paper: self.sepia_paper,
            sepia_ink: self.sepia_ink,
            pages: self.pages.clone(),
            frame_rects: self.frame_rects.clone(),
            overlay_rects: self.overlay_rects.clone(),
            gpu_sync: Arc::clone(&self.gpu_sync),
        }
    }
}
