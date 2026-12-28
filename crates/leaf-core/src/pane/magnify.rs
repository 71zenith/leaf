/// Zoom/jitter limits for a magnifier lens (from `[magnify]` config).
#[derive(Debug, Clone, Copy)]
pub struct MagnifyLimits {
    pub min_zoom: f32,
    pub max_zoom: f32,
    pub jitter_px: f32,
    pub box_min: (f32, f32),
    pub box_max: (f32, f32),
}

fn clamp_to_pane(value: f32, extent: f32) -> f32 {
    value.clamp(0.0, extent.max(1.0))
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
    pub fn centered_in(
        pane_w: f32,
        pane_h: f32,
        initial_pos: Option<(f32, f32)>,
        default_zoom: f32,
        box_size: (f32, f32),
        limits: MagnifyLimits,
    ) -> Self {
        // A 0x0 viewport (before first layout) must not pin the lens to the origin corner.
        if pane_w < 10.0 || pane_h < 10.0 {
            tracing::debug!(
                pane_w,
                pane_h,
                "magnify viewport too small; falling back to default dimensions"
            );
        }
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
        let clamped_box = (
            box_size.0.clamp(box_min.0, box_max.0),
            box_size.1.clamp(box_min.1, box_max.1),
        );
        // Keep the initial lens fully inside the pane when opened near an edge.
        let half_w = clamped_box.0 * 0.5;
        let half_h = clamped_box.1 * 0.5;
        let cx = if eff_w > clamped_box.0 {
            pos.0.clamp(half_w, eff_w - half_w)
        } else {
            eff_w * 0.5
        };
        let cy = if eff_h > clamped_box.1 {
            pos.1.clamp(half_h, eff_h - half_h)
        } else {
            eff_h * 0.5
        };
        let zoom_min = limits.min_zoom.min(limits.max_zoom);
        let zoom_max = limits.min_zoom.max(limits.max_zoom);
        Self {
            zoom_factor: default_zoom.clamp(zoom_min, zoom_max),
            zoom_min,
            zoom_max,
            jitter_px: limits.jitter_px,
            box_min,
            box_max,
            center_pane_pos: (cx, cy),
            box_size_px: clamped_box,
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
        // Anchor only on the transition into keyboard reticle: re-anchoring every
        // nudge lets mouse drift ratchet the jitter threshold away from the original.
        if self.reticle_anchor_mouse.is_none() {
            self.reticle_anchor_mouse = Some(last_mouse);
        }
        self.center_pane_pos.0 = clamp_to_pane(self.center_pane_pos.0 + dx, pane_w);
        self.center_pane_pos.1 = clamp_to_pane(self.center_pane_pos.1 + dy, pane_h);
    }

    /// Smooth mouse tracking while ignoring mouse jitter `< 8px` after keyboard reticle movement.
    pub fn on_mouse_move(&mut self, pos: (f32, f32), pane_w: f32, pane_h: f32) {
        if self.keyboard_reticle
            && let Some((ax, ay)) = self.reticle_anchor_mouse
        {
            let dist = (pos.0 - ax).hypot(pos.1 - ay);
            if dist < self.jitter_px {
                // Ignored jitter must not re-anchor the threshold.
                tracing::trace!(
                    dist,
                    jitter_px = self.jitter_px,
                    "magnify ignored mouse jitter"
                );
                return;
            }
        }
        self.keyboard_reticle = false;
        self.reticle_anchor_mouse = None;
        self.center_pane_pos = (clamp_to_pane(pos.0, pane_w), clamp_to_pane(pos.1, pane_h));
    }

    pub fn resize_box(&mut self, dw: f32, dh: f32) {
        self.box_size_px.0 = (self.box_size_px.0 + dw).clamp(self.box_min.0, self.box_max.0);
        self.box_size_px.1 = (self.box_size_px.1 + dh).clamp(self.box_min.1, self.box_max.1);
    }

    pub fn step_zoom(&mut self, zoom_in: bool, step: f32) {
        let s = step.clamp(0.1, 2.0);
        let delta = if zoom_in { s } else { -s };
        let next = self.zoom_factor + delta;
        let inv = (1.0 / s).round().max(1.0);
        let snapped = (next * inv).round() / inv;
        let prev = self.zoom_factor;
        self.zoom_factor = snapped.clamp(self.zoom_min, self.zoom_max);
        tracing::trace!(
            prev,
            next = self.zoom_factor,
            zoom_in,
            "magnify zoom stepped"
        );
    }

    /// Clamped `[x, y, w, h]` rect inside the active pane bounds.
    pub fn lens_rect_in_pane(&self, pane_w: f32, pane_h: f32) -> [f32; 4] {
        let w = self.box_size_px.0.min((pane_w - 16.0).max(80.0));
        let h = self.box_size_px.1.min((pane_h - 16.0).max(60.0));
        // Clamp the centre first (with box/2 + 8px inset when the pane fits the box),
        // then centre the box on it.
        let lo_x = 8.0 + w * 0.5;
        let hi_x = pane_w - 8.0 - w * 0.5;
        let center_x = if lo_x <= hi_x {
            self.center_pane_pos.0.clamp(lo_x, hi_x)
        } else {
            clamp_to_pane(self.center_pane_pos.0, pane_w)
        };
        let lo_y = 8.0 + h * 0.5;
        let hi_y = pane_h - 8.0 - h * 0.5;
        let center_y = if lo_y <= hi_y {
            self.center_pane_pos.1.clamp(lo_y, hi_y)
        } else {
            clamp_to_pane(self.center_pane_pos.1, pane_h)
        };
        let x = (center_x - w * 0.5).clamp(8.0, (pane_w - w - 8.0).max(8.0));
        let y = (center_y - h * 0.5).clamp(8.0, (pane_h - h - 8.0).max(8.0));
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
        let magnify = MagnifyState::centered_in(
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
        let [x, y, w, h] = magnify.lens_rect_in_pane(1000.0, 800.0);
        assert_eq!((x, y, w, h), (8.0, 8.0, 280.0, 180.0));
        assert_eq!(x + w * 0.5, 148.0);
        assert_eq!(y + h * 0.5, 98.0);

        // Interior centre is unchanged.
        let magnify = MagnifyState::centered_in(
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
        let [x, y, w, h] = magnify.lens_rect_in_pane(1000.0, 800.0);
        assert_eq!(x + w * 0.5, 500.0);
        assert_eq!(y + h * 0.5, 400.0);

        // Tiny-pane floors are preserved (rect may overflow the pane).
        let magnify = MagnifyState::centered_in(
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
        let [x, y, w, h] = magnify.lens_rect_in_pane(50.0, 40.0);
        assert_eq!((x, y, w, h), (8.0, 8.0, 80.0, 60.0));
    }

    #[test]
    fn reticle_anchor_does_not_ratchet_on_jitter_or_nudges() {
        let mut magnify = MagnifyState::centered_in(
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
        magnify.move_reticle(24.0, 0.0, 1000.0, 800.0, (500.0, 400.0));
        magnify.on_mouse_move((504.0, 400.0), 1000.0, 800.0);
        assert!(magnify.keyboard_reticle);

        // A later keyboard nudge with drifted last_mouse keeps the
        // original anchor, so 9px from the original anchor is accepted.
        magnify.move_reticle(24.0, 0.0, 1000.0, 800.0, (504.0, 400.0));
        assert_eq!(magnify.reticle_anchor_mouse, Some((500.0, 400.0)));
        magnify.on_mouse_move((509.0, 400.0), 1000.0, 800.0);
        assert!(!magnify.keyboard_reticle);
        assert_eq!(magnify.center_pane_pos.0, 509.0);
    }

    #[test]
    fn lens_rect_handles_ulp_boundary_and_inverted_zoom_limits() {
        let magnify = MagnifyState::centered_in(
            256.0,
            256.0,
            Some((128.0, 128.0)),
            2.0,
            (240.000_02_f32, 240.000_02_f32),
            MagnifyLimits {
                min_zoom: 6.0,
                max_zoom: 1.5,
                jitter_px: 8.0,
                box_min: (240.000_02_f32, 240.000_02_f32),
                box_max: (720.0, 540.0),
            },
        );
        let rect = magnify.lens_rect_in_pane(256.0, 256.0);
        assert!(rect.iter().all(|v| v.is_finite()));
        assert!((1.5..=6.0).contains(&magnify.zoom_factor));
    }
}
