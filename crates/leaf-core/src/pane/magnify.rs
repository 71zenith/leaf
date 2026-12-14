pub const MAGNIFY_MIN_ZOOM: f32 = 1.5;
pub const MAGNIFY_MAX_ZOOM: f32 = 6.0;
pub const MAGNIFY_ZOOM_STEP: f32 = 0.5;
pub const MAGNIFY_MOUSE_JITTER_THRESHOLD_PX: f32 = 8.0;

#[derive(Debug, Clone)]
pub struct MagnifyState {
    pub zoom_factor: f32,
    pub center_pane_pos: (f32, f32),
    pub box_size_px: (f32, f32),
    pub keyboard_reticle: bool,
    pub reticle_anchor_mouse: Option<(f32, f32)>,
}

impl MagnifyState {
    pub fn centered_in(pane_w: f32, pane_h: f32, initial_pos: Option<(f32, f32)>) -> Self {
        let pos = initial_pos.unwrap_or((pane_w * 0.5, pane_h * 0.5));
        Self {
            zoom_factor: 3.0,
            center_pane_pos: (
                pos.0.clamp(0.0, pane_w.max(1.0)),
                pos.1.clamp(0.0, pane_h.max(1.0)),
            ),
            box_size_px: (280.0, 180.0),
            keyboard_reticle: false,
            reticle_anchor_mouse: None,
        }
    }

    pub fn move_reticle(&mut self, dx: f32, dy: f32, pane_w: f32, pane_h: f32, last_mouse: (f32, f32)) {
        self.keyboard_reticle = true;
        self.reticle_anchor_mouse = Some(last_mouse);
        self.center_pane_pos.0 = (self.center_pane_pos.0 + dx).clamp(0.0, pane_w.max(1.0));
        self.center_pane_pos.1 = (self.center_pane_pos.1 + dy).clamp(0.0, pane_h.max(1.0));
    }

    /// Smooth mouse tracking while ignoring mouse jitter `< 8px` after keyboard reticle movement.
    pub fn on_mouse_move(&mut self, pos: (f32, f32), pane_w: f32, pane_h: f32) {
        if self.keyboard_reticle
            && let Some((ax, ay)) = self.reticle_anchor_mouse
        {
            let dist = (pos.0 - ax).hypot(pos.1 - ay);
            if dist < MAGNIFY_MOUSE_JITTER_THRESHOLD_PX {
                return;
            }
        }
        self.keyboard_reticle = false;
        self.reticle_anchor_mouse = None;
        self.center_pane_pos = (
            pos.0.clamp(0.0, pane_w.max(1.0)),
            pos.1.clamp(0.0, pane_h.max(1.0)),
        );
    }

    pub fn resize_box(&mut self, dw: f32, dh: f32) {
        self.box_size_px.0 = (self.box_size_px.0 + dw).clamp(140.0, 720.0);
        self.box_size_px.1 = (self.box_size_px.1 + dh).clamp(90.0, 540.0);
    }

    pub fn step_zoom(&mut self, zoom_in: bool) {
        let delta = if zoom_in {
            MAGNIFY_ZOOM_STEP
        } else {
            -MAGNIFY_ZOOM_STEP
        };
        let next = self.zoom_factor + delta;
        let snapped = (next * 2.0).round() * 0.5;
        self.zoom_factor = snapped.clamp(MAGNIFY_MIN_ZOOM, MAGNIFY_MAX_ZOOM);
    }

    /// Clamped `[x, y, w, h]` rect inside the active pane bounds.
    pub fn lens_rect_in_pane(&self, pane_w: f32, pane_h: f32) -> [f32; 4] {
        let w = self.box_size_px.0.min((pane_w - 16.0).max(80.0));
        let h = self.box_size_px.1.min((pane_h - 16.0).max(60.0));
        let x = (self.center_pane_pos.0 - w * 0.5).clamp(8.0, (pane_w - w - 8.0).max(8.0));
        let y = (self.center_pane_pos.1 - h * 0.5).clamp(8.0, (pane_h - h - 8.0).max(8.0));
        [x, y, w, h]
    }

    pub fn status_badge(&self) -> String {
        format!("MAGNIFY {:.1}X", self.zoom_factor)
    }
}
