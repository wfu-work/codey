//! Desktop GPUI avatar widgets layered on `codey_core::bots`.

pub use codey_core::bots::*;

#[cfg(feature = "app")]
use gpui_kit::component::ActiveTheme as _;
#[cfg(feature = "app")]
use gpui_kit::*;

/// A lively bouncing + wiggling bot avatar shown while the bot is actively
/// working on a reply.
#[cfg(feature = "app")]
pub fn working_avatar(face: &str, seed: &str, size: Pixels, anim_id: impl Into<ElementId>, cx: &App) -> AnyElement {
    let dark = cx.theme().is_dark();
    let mascot = crate::bot_avatars::parse(face);
    let anim_id = anim_id.into();
    let box_w = size + px(4.);
    let box_h = size + px(6.);

    // Quantized tilt frames (-12°..+12° in 4° steps = 7 cached SVGs max per bot).
    const TILT_STEPS: [i8; 7] = [-12, -8, -4, 0, 4, 8, 12];

    let animated: AnyElement = if let Some((shape, color)) = mascot {
        div()
            .flex()
            .items_center()
            .justify_center()
            .with_animation(
                anim_id,
                Animation::new(std::time::Duration::from_millis(1200)).repeat(),
                move |el, delta| {
                    let phase = delta * std::f32::consts::TAU;
                    // Two playful gentle hops per cycle + continuous head wiggle.
                    let hop = phase.sin().abs();
                    let lift = hop.powf(0.85) * 4.5;
                    let sway = phase.cos() * 1.4;
                    let raw_deg = (phase.sin() * 12.0).round() as i8;
                    let deg = TILT_STEPS
                        .into_iter()
                        .min_by_key(|step| (step - raw_deg).abs())
                        .unwrap_or(0);
                    let image = crate::bot_avatars::image(
                        shape,
                        color,
                        crate::bot_avatars::AvatarStyle::Tilted { dark, deg },
                    );
                    el.size(size)
                        .mb(px(lift))
                        .ml(px(sway))
                        .child(img(image).size(size).object_fit(ObjectFit::Contain))
                },
            )
            .into_any_element()
    } else {
        let icon = avatar(face, seed, size, cx);
        div()
            .flex()
            .items_center()
            .justify_center()
            .child(icon)
            .with_animation(
                anim_id,
                Animation::new(std::time::Duration::from_millis(1200)).repeat(),
                move |el, delta| {
                    let phase = delta * std::f32::consts::TAU;
                    let lift = phase.sin().abs().powf(0.85) * 4.5;
                    let sway = phase.cos() * 1.4;
                    el.mb(px(lift)).ml(px(sway))
                },
            )
            .into_any_element()
    };

    div()
        .w(box_w)
        .h(box_h)
        .flex_none()
        .flex()
        .items_end()
        .justify_center()
        .child(animated)
        .into_any_element()
}

/// A bot's face: its built-in mascot avatar, or its legacy emoji on a tinted disc of `size`.
#[cfg(feature = "app")]
pub fn avatar(face: &str, seed: &str, size: Pixels, cx: &App) -> Div {
    let theme = cx.theme();
    if let Some((shape, color)) = crate::bot_avatars::parse(face) {
        let image = crate::bot_avatars::image(
            shape,
            color,
            crate::bot_avatars::AvatarStyle::Compact { dark: theme.is_dark() },
        );
        return div()
            .size(size)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(img(image).size(size).object_fit(ObjectFit::Contain));
    }
    let hue = seed.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 360;
    let tint = hsla(hue as f32 / 360., 0.55, if theme.is_dark() { 0.32 } else { 0.86 }, 1.);
    div()
        .size(size)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(tint)
        .text_size(size * 0.58)
        .line_height(size)
        .child(SharedString::from(face.to_string()))
}

