//! Centralized motion tokens: durations, easings, springs, travel distances, and shadow curves.
#![allow(dead_code)]

use std::time::Duration;

use gpui_kit::{
    Pixels,
    base::{Easing, Spring, Transition},
    px,
};

// ── Durations (aligned with mymail/internal/ui/theme.go) ────────────────────

/// Tactile micro-interactions: hover tint, close icon rotate, chevron fold.
pub const TACTILE: Duration = Duration::from_millis(140);
/// List & navigation row highlight smoothing.
pub const ROW: Duration = Duration::from_millis(145);
/// Custom popup / floating panel entrance.
pub const POPUP_ENTER: Duration = Duration::from_millis(160);
/// Custom popup / floating panel exit (snappier than enter).
pub const POPUP_EXIT: Duration = Duration::from_millis(110);
/// Section / conversation content entrance.
pub const ENTER_CONTENT: Duration = Duration::from_millis(180);
/// Collapsible panel entrance.
pub const EXPAND_ENTER: Duration = Duration::from_millis(200);
/// Collapsible panel exit.
pub const EXPAND_EXIT: Duration = Duration::from_millis(140);
/// Expanding pill width & label reveal.
pub const EXPAND_BTN: Duration = Duration::from_millis(185);
/// Morphing action button state transition.
pub const MORPH_BTN: Duration = Duration::from_millis(170);
/// Single bounded 360° spin for refresh/sync icons.
pub const SPIN_ONCE: Duration = Duration::from_millis(520);
/// Smooth progress / meter damping.
pub const PROGRESS: Duration = Duration::from_millis(260);

// ── Travel distances ────────────────────────────────────────────────────────

pub const SLIDE_CONTENT_X: Pixels = px(8.);
pub const SLIDE_CONTENT_Y: Pixels = px(6.);
pub const SLIDE_POPUP_Y: Pixels = px(-5.);
pub const SLIDE_PANEL_Y: Pixels = px(-4.);
pub const SLIDE_EXPAND_LABEL_X: Pixels = px(-3.);

// ── Physical springs (auto-settling, velocity-preserving) ───────────────────

/// Snappy spring for Magic Move pills, underlines, and rail indicators.
/// Slight damping (0.86) gives crisp responsiveness without noticeable bounce.
pub const SPRING_SNAPPY: Spring = Spring::new(Duration::from_millis(220))
    .with_damping(0.86)
    .with_epsilon(0.1);

/// Critically damped smooth spring (damping = 1.0, zero overshoot) for bounded
/// layout geometry like sidebar width and collapsible panels.
pub const SPRING_SMOOTH: Spring = Spring::new(Duration::from_millis(280))
    .with_damping(1.0)
    .with_epsilon(0.1);

/// Normalized 0..1 control spring (toggles, normalized factors).
pub const SPRING_CONTROL: Spring = Spring::new(Duration::from_millis(180))
    .with_damping(0.92)
    .with_epsilon(0.002);

// ── Easing & Transition builders ────────────────────────────────────────────

/// Crisp decelerating entrance curve (matches GPUI Component `easing_enter`).
pub fn enter_easing() -> Easing {
    Easing::cubic_bezier(0.16, 1.0, 0.3, 1.0).expect("static enter curve is valid")
}

/// Fast-accelerating exit curve (matches GPUI Component `easing_exit`).
pub fn exit_easing() -> Easing {
    Easing::cubic_bezier(0.4, 0.0, 1.0, 1.0).expect("static exit curve is valid")
}

pub fn tactile() -> Transition {
    Transition::new(TACTILE).easing(enter_easing())
}

pub fn row() -> Transition {
    Transition::new(ROW).easing(enter_easing())
}

pub fn enter_content() -> Transition {
    Transition::new(ENTER_CONTENT).easing(enter_easing())
}

pub fn popup_enter() -> Transition {
    Transition::new(POPUP_ENTER).easing(enter_easing())
}

pub fn popup_exit() -> Transition {
    Transition::new(POPUP_EXIT).easing(exit_easing())
}

pub fn expand_enter() -> Transition {
    Transition::new(EXPAND_ENTER).easing(enter_easing())
}

pub fn expand_exit() -> Transition {
    Transition::new(EXPAND_EXIT).easing(exit_easing())
}

pub fn expand_btn() -> Transition {
    Transition::new(EXPAND_BTN).easing(enter_easing())
}

pub fn morph_btn() -> Transition {
    Transition::new(MORPH_BTN).easing(enter_easing())
}

pub fn progress() -> Transition {
    Transition::new(PROGRESS).easing(enter_easing())
}

/// Non-linear shadow alpha ramp (`t^3`) so shadows on translucent entering
/// surfaces never look dark/muddy during the initial frames.
#[inline]
pub fn shadow_alpha(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    t * t * t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_alpha_clamps_and_ramps_cubically() {
        assert_eq!(shadow_alpha(-0.5), 0.0);
        assert_eq!(shadow_alpha(0.0), 0.0);
        assert!((shadow_alpha(0.5) - 0.125).abs() < 1e-6);
        assert_eq!(shadow_alpha(1.0), 1.0);
        assert_eq!(shadow_alpha(2.0), 1.0);
    }

    #[test]
    fn easing_curves_are_valid_and_bounded() {
        let enter = enter_easing();
        let exit = exit_easing();
        assert_eq!(enter.sample(0.0), 0.0);
        assert_eq!(enter.sample(1.0), 1.0);
        assert!(enter.sample(0.5) > 0.5);
        assert_eq!(exit.sample(0.0), 0.0);
        assert_eq!(exit.sample(1.0), 1.0);
        assert!(exit.sample(0.5) < 0.5);
    }
}
