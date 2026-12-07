//! Native GPUI chart painters (radial arc gauge, stacked histogram, segmented capsule)
//! and axis scaling / accent color helpers.

use super::*;

// ---- Native GPUI Painters ---------------------------------------------------

/// Paint a crisp radial arc gauge (12 o'clock clockwise) with an optional
/// expected-pace indicator dot on the ring.
pub(super) fn paint_radial_gauge(
    bounds: Bounds<Pixels>,
    remaining_frac: f32,
    expected_frac: Option<f32>,
    arc_color: Hsla,
    track_color: Hsla,
    pace_color: Hsla,
    window: &mut Window,
) {
    let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
    let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
    let stroke_w = 4.2f32;
    let r = (f32::from(bounds.size.width).min(f32::from(bounds.size.height)) * 0.5 - stroke_w).max(4.0);

    let full_circle = |steps: usize, start_angle: f32, sweep: f32, color: Hsla, window: &mut Window| {
        if sweep <= 0.001 {
            return;
        }
        let mut pb = PathBuilder::stroke(px(stroke_w));
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let a = start_angle + sweep * t;
            let pt = point(px(cx + r * a.cos()), px(cy + r * a.sin()));
            if i == 0 {
                pb.move_to(pt);
            } else {
                pb.line_to(pt);
            }
        }
        if let Ok(path) = pb.build() {
            window.paint_path(path, color);
        }
    };

    let start = -std::f32::consts::FRAC_PI_2;
    let tau = std::f32::consts::TAU;

    // 1. Background ring track
    full_circle(56, start, tau, track_color, window);

    // 2. Remaining quota arc + soft rounded endcaps
    let frac = remaining_frac.clamp(0.0, 1.0);
    if frac > 0.005 {
        let sweep = tau * frac;
        let steps = ((sweep / tau) * 56.0).ceil().max(8.0) as usize;
        full_circle(steps, start, sweep, arc_color, window);
        let cap_r = stroke_w * 0.5;
        for angle in [start, start + sweep] {
            let cap = Bounds {
                origin: point(px(cx + r * angle.cos() - cap_r), px(cy + r * angle.sin() - cap_r)),
                size: size(px(stroke_w), px(stroke_w)),
            };
            window.paint_quad(fill(cap, arc_color).corner_radii(px(cap_r)));
        }
    }

    // 3. Expected-pace radial marker dot
    if let Some(exp) = expected_frac {
        let a = start + tau * exp.clamp(0.0, 1.0);
        let dot_r = 2.4f32;
        let dot = Bounds {
            origin: point(px(cx + r * a.cos() - dot_r), px(cy + r * a.sin() - dot_r)),
            size: size(px(dot_r * 2.0), px(dot_r * 2.0)),
        };
        window.paint_quad(fill(dot, pace_color).corner_radii(px(dot_r)));
    }
}

/// Paint a crisp stacked vertical bar histogram (one column per hour or day).
pub(super) fn paint_stacked_histogram(
    bounds: Bounds<Pixels>,
    columns: &[Vec<(Hsla, f64)>],
    y_max: f64,
    grid_color: Hsla,
    empty_bar_color: Hsla,
    window: &mut Window,
) {
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y) + 4.0;
    let width = f32::from(bounds.size.width).max(1.0);
    let height = (f32::from(bounds.size.height) - 6.0).max(1.0);
    let bottom = top + height;

    // 3 subtle horizontal reference lines (top, mid, baseline)
    for frac in [0.0f32, 0.5, 1.0] {
        let y = top + height * frac;
        let line = Bounds {
            origin: point(px(left), px(y)),
            size: size(px(width), px(1.)),
        };
        window.paint_quad(fill(line, grid_color));
    }

    let n = columns.len();
    if n == 0 || y_max <= 0.0 {
        return;
    }

    let slot_w = width / n as f32;
    let gap = if n > 40 {
        1.5
    } else if n > 16 {
        4.0
    } else {
        10.0
    };
    let bar_w = (slot_w - gap).clamp(2.5, 34.0);
    let seg_gap = 1.5f32;
    let radius = px((bar_w * 0.25).min(4.0));

    for (i, col) in columns.iter().enumerate() {
        let x = left + i as f32 * slot_w + (slot_w - bar_w) * 0.5;
        if col.is_empty() {
            // Subtle placeholder tick on empty buckets for rhythmic visual cadence
            let stub = Bounds {
                origin: point(px(x), px(bottom - 3.0)),
                size: size(px(bar_w), px(3.0)),
            };
            window.paint_quad(fill(stub, empty_bar_color).corner_radii(px(1.5)));
            continue;
        }

        let mut cursor_y = bottom;
        let count = col.len();
        for (s_idx, &(color, val)) in col.iter().enumerate() {
            let seg_h = ((val / y_max) as f32 * height).max(3.0);
            let y = (cursor_y - seg_h).max(top);
            let actual_h = (cursor_y - y).max(2.0);
            let is_top = s_idx + 1 == count;
            let is_bottom = s_idx == 0;
            let rect = Bounds {
                origin: point(px(x), px(y)),
                size: size(px(bar_w), px(actual_h)),
            };
            let radii = Corners {
                top_left: if is_top { radius } else { px(1.) },
                top_right: if is_top { radius } else { px(1.) },
                bottom_left: if is_bottom { px(1.5) } else { px(1.) },
                bottom_right: if is_bottom { px(1.5) } else { px(1.) },
            };
            window.paint_quad(fill(rect, color).corner_radii(radii));
            cursor_y = y - seg_gap;
            if cursor_y <= top {
                break;
            }
        }
    }
}

pub(super) fn paint_segmented_capsule(
    bounds: Bounds<Pixels>,
    segs: &[(f32, Hsla)],
    track_color: Hsla,
    window: &mut Window,
) {
    let r = px(3.);
    if segs.is_empty() {
        window.paint_quad(fill(bounds, track_color).corner_radii(r));
        return;
    }
    let gap = px(2.);
    let total_gap = gap * (segs.len().saturating_sub(1) as f32);
    let usable_w = (bounds.size.width - total_gap).max(px(0.));
    let mut x = bounds.origin.x;
    for (idx, &(frac, color)) in segs.iter().enumerate() {
        let is_first = idx == 0;
        let is_last = idx + 1 == segs.len();
        let w = if is_last {
            (bounds.origin.x + bounds.size.width - x).max(px(3.))
        } else {
            (usable_w * frac).max(px(3.))
        };
        let rect = Bounds {
            origin: point(x, bounds.origin.y),
            size: size(w, bounds.size.height),
        };
        let radii = Corners {
            top_left: if is_first { r } else { px(0.) },
            bottom_left: if is_first { r } else { px(0.) },
            top_right: if is_last { r } else { px(0.) },
            bottom_right: if is_last { r } else { px(0.) },
        };
        window.paint_quad(fill(rect, color).corner_radii(radii));
        x += w + gap;
    }
}

pub(super) fn nice_axis_max(raw: f64, cost_mode: bool) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        return if cost_mode { 10.0 } else { 1_000.0 };
    }
    let exp = raw.log10().floor();
    let base = 10f64.powf(exp);
    let norm = raw / base;
    let nice = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 3.0 {
        3.0
    } else if norm <= 5.0 {
        5.0
    } else if norm <= 6.0 {
        6.0
    } else if norm <= 8.0 {
        8.0
    } else {
        10.0
    };
    nice * base
}

pub(super) fn quota_status_color(remaining_pct: f64, theme: &gpui_kit::component::Theme) -> Hsla {
    if remaining_pct <= 15.0 {
        theme.danger
    } else if remaining_pct <= 35.0 {
        theme.warning
    } else {
        theme.success
    }
}

pub(super) fn agent_accent(agent: &str, dark: bool) -> Hsla {
    let base = canonical_agent_id(agent);
    match base.as_str() {
        "claude" => rgb(0xd97757).into(),
        "codex" => {
            if dark {
                rgb(0x7c8aff).into()
            } else {
                rgb(0x4f5ee6).into()
            }
        }
        "antigravity" => {
            if dark {
                rgb(0x38bdf8).into()
            } else {
                rgb(0x0284c7).into()
            }
        }
        "gemini" => rgb(0x3186ff).into(),
        "opencode" => rgb(0x10b981).into(),
        "cursor" => rgb(0x14b8a6).into(),
        "kimi" => rgb(0x2563eb).into(),
        "grok" => rgb(0x8b5cf6).into(),
        "pi" => rgb(0xd97706).into(),
        "openclaw" => rgb(0xef4444).into(),
        _ => {
            let palette = [0x6366f1, 0x14b8a6, 0xf59e0b, 0xec4899, 0x84cc16];
            let hash = base
                .bytes()
                .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
            rgb(palette[hash % palette.len()]).into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{agent_accent, nice_axis_max};

    #[test]
    fn nice_axis_max_handles_edge_cases_and_power_of_ten_steps() {
        assert_eq!(nice_axis_max(0.0, true), 10.0);
        assert_eq!(nice_axis_max(-5.0, true), 10.0);
        assert_eq!(nice_axis_max(f64::NAN, true), 10.0);
        assert_eq!(nice_axis_max(f64::INFINITY, false), 1_000.0);
        assert_eq!(nice_axis_max(0.0, false), 1_000.0);

        assert_eq!(nice_axis_max(1.0, true), 1.0);
        assert_eq!(nice_axis_max(1.2, true), 2.0);
        assert_eq!(nice_axis_max(2.4, true), 3.0);
        assert_eq!(nice_axis_max(4.1, true), 5.0);
        assert_eq!(nice_axis_max(5.5, true), 6.0);
        assert_eq!(nice_axis_max(7.2, true), 8.0);
        assert_eq!(nice_axis_max(8.5, true), 10.0);
        assert_eq!(nice_axis_max(14_200.0, false), 20_000.0);
    }

    #[test]
    fn agent_accent_is_deterministic_and_resolves_cloned_profiles() {
        let claude = agent_accent("claude", true);
        let claude_copy = agent_accent("claude-profile-work", true);
        assert_eq!(claude, claude_copy);

        // Codex and Antigravity adapt contrast between light and dark themes.
        assert_ne!(agent_accent("codex", true), agent_accent("codex", false));
        assert_ne!(agent_accent("antigravity", true), agent_accent("antigravity", false));

        // Unknown custom agents hash deterministically to a palette accent.
        assert_eq!(agent_accent("my-custom-agent", true), agent_accent("my-custom-agent", false));
    }
}
