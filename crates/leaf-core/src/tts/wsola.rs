use std::f32::consts::PI;

/// Pitch-preserving WSOLA time-stretcher for mono PCM. `speed` is clamped to
/// `0.5..=2.0`; within 1% of `1.0` the input samples are returned unchanged.
pub fn time_stretch_mono(samples: &[f32], sample_rate: u32, speed: f32) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let speed = if speed.is_finite() {
        speed.clamp(0.5, 2.0)
    } else {
        tracing::warn!(speed, "non-finite WSOLA speed; defaulting to 1.0");
        1.0
    };
    if (speed - 1.0).abs() < 0.01 {
        return samples.to_vec();
    }

    let sr = sample_rate.max(8_000) as usize;
    let win_len = ((sr * 20) / 1000).max(64) & !1; // ~20ms even window
    if samples.len() <= win_len {
        return samples.to_vec();
    }

    let syn_hop = win_len / 2;
    let ana_hop = (syn_hop as f32 * speed).round().max(1.0) as usize;
    let tolerance = (syn_hop / 2).max(16);

    let window: Vec<f32> = (0..win_len)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (win_len - 1) as f32).cos()))
        .collect();

    let expected_out = ((samples.len() as f32 / speed) as usize).max(win_len) + win_len;
    let mut out = vec![0.0f32; expected_out];
    let mut norm = vec![0.0f32; expected_out];

    let mut in_pos: usize = 0;
    let mut out_pos: usize = 0;

    while in_pos + win_len <= samples.len() {
        let best_pos = if out_pos == 0 {
            in_pos
        } else {
            let search_start = in_pos.saturating_sub(tolerance);
            let search_end = (in_pos + tolerance).min(samples.len() - win_len);
            let mut best = in_pos.clamp(search_start, search_end);
            let mut best_score = f32::NEG_INFINITY;
            let ref_slice = &out[out_pos..out_pos + syn_hop];
            for cand in search_start..=search_end {
                let mut score = 0.0f32;
                // Stride by 2 for faster correlation without losing pitch lock.
                let mut k = 0;
                while k < syn_hop {
                    score += ref_slice[k] * samples[cand + k];
                    k += 2;
                }
                if score > best_score {
                    best_score = score;
                    best = cand;
                }
            }
            best
        };

        if out_pos + win_len > out.len() {
            out.resize(out_pos + win_len, 0.0);
            norm.resize(out_pos + win_len, 0.0);
        }
        for i in 0..win_len {
            let w = window[i];
            out[out_pos + i] += samples[best_pos + i] * w;
            norm[out_pos + i] += w;
        }

        out_pos += syn_hop;
        // Advance by nominal analysis hop so silence at speed=0.5 never stalls.
        in_pos = in_pos.saturating_add(ana_hop);
    }

    let final_len = (out_pos + syn_hop).min(out.len());
    out.truncate(final_len);
    for (s, w) in out.iter_mut().zip(norm.iter()) {
        if *w > 1e-4 {
            *s /= *w;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_wave(sr: u32, hz: f32, secs: f32) -> Vec<f32> {
        let n = (sr as f32 * secs) as usize;
        (0..n)
            .map(|i| (2.0 * PI * hz * i as f32 / sr as f32).sin())
            .collect()
    }

    #[test]
    fn empty_and_unity_speed_passthrough() {
        assert!(time_stretch_mono(&[], 24_000, 1.5).is_empty());
        let input = sine_wave(24_000, 440.0, 0.2);
        assert_eq!(time_stretch_mono(&input, 24_000, 1.0), input);
    }

    #[test]
    fn stretches_duration_for_half_and_double_speed() {
        let input = sine_wave(24_000, 220.0, 0.5);
        let slow = time_stretch_mono(&input, 24_000, 0.5);
        let fast = time_stretch_mono(&input, 24_000, 2.0);
        let mid = time_stretch_mono(&input, 24_000, 1.5);

        assert!(slow.iter().all(|s| s.is_finite()));
        assert!(fast.iter().all(|s| s.is_finite()));
        assert!(mid.iter().all(|s| s.is_finite()));

        let ratio_slow = slow.len() as f32 / input.len() as f32;
        let ratio_fast = fast.len() as f32 / input.len() as f32;
        let ratio_mid = mid.len() as f32 / input.len() as f32;

        assert!((1.7..=2.3).contains(&ratio_slow), "slow ratio {ratio_slow}");
        assert!(
            (0.35..=0.65).contains(&ratio_fast),
            "fast ratio {ratio_fast}"
        );
        assert!((0.55..=0.80).contains(&ratio_mid), "1.5x ratio {ratio_mid}");
    }
}
