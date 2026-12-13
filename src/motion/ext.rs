//! Declarative one-line element extensions for common finite entrance and icon motions.
#![allow(dead_code)]

use gpui_kit::{
    Animation, AnimationElement, AnimationExt as _, AnyElement, ElementId, IntoElement, Pixels,
    Styled, Transformation,
    base::animation::{ease_in_out_cubic, ease_out_cubic},
    component::Icon,
    percentage, px,
};

use super::tokens;

/// Fluent finite entrance animations for any `Styled + IntoElement` container.
///
/// All animations use finite durations with GPUI's `with_animation`, so they
/// automatically respect `cx.reduce_motion()` and stop scheduling frames at `1.0`.
pub trait MotionExt: IntoElement + Styled + Sized + 'static {
    /// Smoothly fade in (`0 -> 1`) over `ENTER_CONTENT` (180ms).
    fn enter_fade(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        self.with_animation(
            id,
            Animation::new(tokens::ENTER_CONTENT).with_easing(ease_out_cubic),
            |el, delta| el.opacity(delta),
        )
    }

    /// Slide vertically from `offset` to `0` while fading in (`0 -> 1`).
    fn enter_slide_y(self, id: impl Into<ElementId>, offset: Pixels) -> AnimationElement<Self> {
        let start: f32 = offset.into();
        self.relative().with_animation(
            id,
            Animation::new(tokens::ENTER_CONTENT).with_easing(ease_out_cubic),
            move |el, delta| el.top(px(start * (1.0 - delta))).opacity(delta),
        )
    }

    /// Slide horizontally from `offset` to `0` while fading in (`0 -> 1`).
    fn enter_slide_x(self, id: impl Into<ElementId>, offset: Pixels) -> AnimationElement<Self> {
        let start: f32 = offset.into();
        self.relative().with_animation(
            id,
            Animation::new(tokens::ENTER_CONTENT).with_easing(ease_out_cubic),
            move |el, delta| el.left(px(start * (1.0 - delta))).opacity(delta),
        )
    }

    /// Floating popup / palette entrance: gentle `-5px -> 0` drop + fade over 160ms.
    fn enter_popup(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        let start: f32 = tokens::SLIDE_POPUP_Y.into();
        self.relative().with_animation(
            id,
            Animation::new(tokens::POPUP_ENTER).with_easing(ease_out_cubic),
            move |el, delta| el.top(px(start * (1.0 - delta))).opacity(delta),
        )
    }

    /// Inline panel entrance: subtle `-4px -> 0` slide + fade over 180ms.
    fn enter_panel(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        let start: f32 = tokens::SLIDE_PANEL_Y.into();
        self.relative().with_animation(
            id,
            Animation::new(tokens::ENTER_CONTENT).with_easing(ease_out_cubic),
            move |el, delta| el.top(px(start * (1.0 - delta))).opacity(delta),
        )
    }
}

impl<E: IntoElement + Styled + Sized + 'static> MotionExt for E {}

/// Icon-specific bounded animations.
pub trait MotionIconExt: Sized {
    /// Perform a single bounded 360° rotation whenever `epoch` increments above `0`.
    ///
    /// When `epoch == 0` (initial mount), renders statically with zero animation overhead.
    fn bounded_spin(self, id: impl Into<ElementId>, epoch: u64) -> AnyElement;
}

impl MotionIconExt for Icon {
    fn bounded_spin(self, id: impl Into<ElementId>, epoch: u64) -> AnyElement {
        if epoch == 0 {
            return self.into_any_element();
        }
        let anim_id = ElementId::NamedChild(id.into().into(), format!("spin-{epoch}").into());
        self.with_animation(
            anim_id,
            Animation::new(tokens::SPIN_ONCE).with_easing(ease_in_out_cubic),
            |icon, delta| icon.transform(Transformation::rotate(percentage(delta))),
        )
        .into_any_element()
    }
}
