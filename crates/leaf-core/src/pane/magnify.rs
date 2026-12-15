/// Zoom/jitter limits for a magnifier lens (from `[magnify]` config).
#[derive(Debug, Clone, Copy)]
pub struct MagnifyLimits {
    pub min_zoom: f32,
    pub max_zoom: f32,
    pub jitter_px: f32,
    pub box_min: (f32, f32),
    pub box_max: (f32, f32),
}

#[derive(Debug, Clone)]
pub struct MagnifyState {
    pub zoom_factor: f32,
    pub zoom_min: f32,
    pub zoom_max: f32,
    pub jitter_px: f32,
    pub box_min: (f32, f32),
    pub box_max: (f32, f32),
    pub center_pane_pos: (f32, f32),
    pub box_size_px: (f32, f32),
    pub keyboard_reticle: bool,
    pub reticle_anchor_mouse: Option<(f32, f32)>,
}

impl MagnifyState {
    pub fn centered_in_with_config(
        pane_w: f32,
        pane_h: f32,
        initial_pos: Option<(f32, f32)>,
        default_zoom: f32,
        box_size: (f32, f32),
        limits: MagnifyLimits,
    ) -> Self {
        // Entering magnify before the first layout report (viewport still
        // 0x0) must not pin the lens centre to the origin corner.
        let (eff_w, eff_h) = (
            if pane_w < 10.0 { 800.0 } else { pane_w },
            if pane_h < 10.0 { 600.0 } else { pane_h },
        );
        let pos = initial_pos.unwrap_or((eff_w * 0.5, eff_h * 0.5));
        // Normalize so an inverted min/max pair cannot panic `clamp`.
        let box_min = (
            limits.box_min.0.min(limits.box_max.0),
            limits.box_min.1.min(limits.box_max.1),
        );
        let box_max = (
            limits.box_min.0.max(limits.box_max.0),
            limits.box_min.1.max(limits.box_max.1),
        );
        Self {
            zoom_factor: default_zoom.clamp(limits.min_zoom, limits.max_zoom),
            zoom_min: limits.min_zoom,
            zoom_max: limits.max_zoom,
            jitter_px: limits.jitter_px,
            box_min,
            box_max,
            center_pane_pos: (
                pos.0.clamp(0.0, eff_w.max(1.0)),
                pos.1.clamp(0.0, eff_h.max(1.0)),
            ),
            box_size_px: (
                box_size.0.clamp(120.0, 900.0),
                box_size.1.clamp(80.0, 700.0),
            ),
            keyboard_reticle: false,
            reticle_anchor_mouse: None,
        }
    }

    pub fn move_reticle(
        &mut self,
        dx: f32,
        dy: f32,
        pane_w: f32,
        pane_h: f32,
        last_mouse: (f32, f32),
    ) {
        self.keyboard_reticle = true;
        // Anchor only on the transition into keyboard reticle. Re-anchoring
        // on every nudge let gradual mouse drift ratchet the 8px jitter
        // threshold away from the original mouse position .
        if self.reticle_anchor_mouse.is_none() {
            self.reticle_anchor_mouse = Some(last_mouse);
        }
        self.center_pane_pos.0 = (self.center_pane_pos.0 + dx).clamp(0.0, pane_w.max(1.0));
        self.center_pane_pos.1 = (self.center_pane_pos.1 + dy).clamp(0.0, pane_h.max(1.0));
    }

    /// Smooth mouse tracking while ignoring mouse jitter `< 8px` after keyboard reticle movement.
    pub fn on_mouse_move(&mut self, pos: (f32, f32), pane_w: f32, pane_h: f32) {
        if self.keyboard_reticle
            && let Some((ax, ay)) = self.reticle_anchor_mouse
        {
            let dist = (pos.0 - ax).hypot(pos.1 - ay);
            if dist < self.jitter_px {
                // Ignored jitter must not re-anchor the threshold.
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
        self.box_size_px.0 = (self.box_size_px.0 + dw).clamp(self.box_min.0, self.box_max.0);
        self.box_size_px.1 = (self.box_size_px.1 + dh).clamp(self.box_min.1, self.box_max.1);
    }

    pub fn step_zoom_with_step(&mut self, zoom_in: bool, step: f32) {
        let s = step.clamp(0.1, 2.0);
        let delta = if zoom_in { s } else { -s };
        let next = self.zoom_factor + delta;
        let inv = (1.0 / s).round().max(1.0);
        let snapped = (next * inv).round() / inv;
        self.zoom_factor = snapped.clamp(self.zoom_min, self.zoom_max);
    }

    /// Clamped `[x, y, w, h]` rect inside the active pane bounds.
    pub fn lens_rect_in_pane(&self, pane_w: f32, pane_h: f32) -> [f32; 4] {
        let w = self.box_size_px.0.min((pane_w - 16.0).max(80.0));
        let h = self.box_size_px.1.min((pane_h - 16.0).max(60.0));
        // Clamp the centre first (with box/2 + 8px inset where the pane
        // can accommodate the box), then centre the box on that clamped
        let cx = if pane_w >= w + 16.0 {
            self.center_pane_pos
                .0
                .clamp(8.0 + w * 0.5, pane_w - 8.0 - w * 0.5)
        } else {
            self.center_pane_pos.0.clamp(0.0, pane_w.max(1.0))
        };
        let cy = if pane_h >= h + 16.0 {
            self.center_pane_pos
                .1
                .clamp(8.0 + h * 0.5, pane_h - 8.0 - h * 0.5)
        } else {
            self.center_pane_pos.1.clamp(0.0, pane_h.max(1.0))
        };
        let x = (cx - w * 0.5).clamp(8.0, (pane_w - w - 8.0).max(8.0));
        let y = (cy - h * 0.5).clamp(8.0, (pane_h - h - 8.0).max(8.0));
        [x, y, w, h]
    }

    pub fn status_badge(&self) -> String {
        format!("MAGNIFY {:.1}X", self.zoom_factor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lens_rect_centre_matches_clamped_centre_at_pane_edge() {
        // Default box 280x180 in a 1000x800 pane, source at the corner:
        // clamped centre is (8+140, 8+90) and the rect is centred on it.
        let mag = MagnifyState::centered_in_with_config(
            1000.0,
            800.0,
            Some((0.0, 0.0)),
            3.0,
            (280.0, 180.0),
            MagnifyLimits {
                min_zoom: 1.5,
                max_zoom: 6.0,
                jitter_px: 8.0,
                box_min: (140.0, 90.0),
                box_max: (720.0, 540.0),
            },
        );
        let [x, y, w, h] = mag.lens_rect_in_pane(1000.0, 800.0);
        assert_eq!((x, y, w, h), (8.0, 8.0, 280.0, 180.0));
        assert_eq!(x + w * 0.5, 148.0);
        assert_eq!(y + h * 0.5, 98.0);

        // Interior centre is unchanged.
        let mag = MagnifyState::centered_in_with_config(
            1000.0,
            800.0,
            Some((500.0, 400.0)),
            3.0,
            (280.0, 180.0),
            MagnifyLimits {
                min_zoom: 1.5,
                max_zoom: 6.0,
                jitter_px: 8.0,
                box_min: (140.0, 90.0),
                box_max: (720.0, 540.0),
            },
        );
        let [x, y, w, h] = mag.lens_rect_in_pane(1000.0, 800.0);
        assert_eq!(x + w * 0.5, 500.0);
        assert_eq!(y + h * 0.5, 400.0);

        // Tiny-pane floors are preserved (rect may overflow the pane).
        let mag = MagnifyState::centered_in_with_config(
            50.0,
            40.0,
            Some((25.0, 20.0)),
            3.0,
            (280.0, 180.0),
            MagnifyLimits {
                min_zoom: 1.5,
                max_zoom: 6.0,
                jitter_px: 8.0,
                box_min: (140.0, 90.0),
                box_max: (720.0, 540.0),
            },
        );
        let [x, y, w, h] = mag.lens_rect_in_pane(50.0, 40.0);
        assert_eq!((x, y, w, h), (8.0, 8.0, 80.0, 60.0));
    }

    #[test]
    fn reticle_anchor_does_not_ratchet_on_jitter_or_nudges() {
        let mut mag = MagnifyState::centered_in_with_config(
            1000.0,
            800.0,
            Some((500.0, 400.0)),
            3.0,
            (280.0, 180.0),
            MagnifyLimits {
                min_zoom: 1.5,
                max_zoom: 6.0,
                jitter_px: 8.0,
                box_min: (140.0, 90.0),
                box_max: (720.0, 540.0),
            },
        );
        mag.move_reticle(24.0, 0.0, 1000.0, 800.0, (500.0, 400.0));
        mag.on_mouse_move((504.0, 400.0), 1000.0, 800.0);
        assert!(mag.keyboard_reticle);

        // A later keyboard nudge with drifted last_mouse keeps the
        // original anchor, so 9px from the original anchor is accepted.
        mag.move_reticle(24.0, 0.0, 1000.0, 800.0, (504.0, 400.0));
        assert_eq!(mag.reticle_anchor_mouse, Some((500.0, 400.0)));
        mag.on_mouse_move((509.0, 400.0), 1000.0, 800.0);
        assert!(!mag.keyboard_reticle);
        assert_eq!(mag.center_pane_pos.0, 509.0);
    }
}
