//! Reusable global animated components built on `gpui-base 0.8.1`.
//!
//! Includes:
//! - [`SlidingTrack`]: horizontal/vertical Magic Move spring indicator (pills, underlines, rails).
//! - [`animated_reveal`]: auto-measured height collapse/expand with opacity & slide.
//! - [`rotating_chevron`]: smooth 0° ↔ 90° folding chevron.
//! - [`AnimatedCloseButton`]: unified close button with 90° hover rotation.
//! - [`MorphActionButton`]: `Idle → Pending → Success / Error` state-morphing pill button.
//! - [`ExpandingPill`]: compact icon pill expanding smoothly to reveal its label on hover.
//! - [`damped_progress`]: smooth 260ms ease-out progress/meter damping.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::{
    AbsoluteLength, AnyElement, App, Bounds, ClickEvent, ElementId, EntityId, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled, Transformation, Window,
    assets::IconName,
    base::{
        ElementExt as _, MotionReveal, Presence, PresencePhase, spring, transition,
    },
    component::{ActiveTheme as _, Icon, Sizable as _, spinner::Spinner},
    div, percentage, prelude::FluentBuilder as _, px,
};

use super::tokens;

// ── 1. Magic Move Sliding Track (Horizontal & Vertical) ─────────────────────

/// Axis along which a [`SlidingTrack`] glides its indicator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlidingAxis {
    Horizontal,
    Vertical,
}

#[derive(Default)]
struct TrackBounds {
    container: Option<Bounds<Pixels>>,
    items: HashMap<usize, Bounds<Pixels>>,
    /// Relative `(pos, extent)` placed during the most recent `render`.
    placed: Option<(Pixels, Pixels)>,
    selected: Option<usize>,
}

impl TrackBounds {
    fn relative_selected(&self, axis: SlidingAxis) -> Option<(Pixels, Pixels, Pixels, Pixels)> {
        let container = self.container?;
        let item = self.items.get(&self.selected?)?;
        let (pos, extent, cross_pos, cross_extent) = match axis {
            SlidingAxis::Horizontal => (
                item.origin.x - container.origin.x,
                item.size.width,
                item.origin.y - container.origin.y,
                item.size.height,
            ),
            SlidingAxis::Vertical => (
                item.origin.y - container.origin.y,
                item.size.height,
                item.origin.x - container.origin.x,
                item.size.width,
            ),
        };
        (extent > px(0.) && cross_extent > px(0.))
            .then_some((pos, extent, cross_pos, cross_extent))
    }
}

/// Measures container + item bounds across frames and drives a velocity-preserving
/// spring indicator along either axis (Magic Move pill, underline, or rail bar).
pub struct SlidingTrack {
    axis: SlidingAxis,
    bounds: Rc<RefCell<TrackBounds>>,
    view: EntityId,
    geometry: Option<(Pixels, Pixels, Pixels, Pixels)>,
}

impl SlidingTrack {
    pub fn new(
        id: impl Into<ElementId>,
        axis: SlidingAxis,
        selected: Option<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let base_id: ElementId = id.into();
        let bounds_id = ElementId::NamedChild(base_id.clone().into(), "sliding-bounds".into());
        let bounds = window
            .use_keyed_state(bounds_id, cx, |_, _| Rc::new(RefCell::new(TrackBounds::default())))
            .read(cx)
            .clone();

        let target = {
            let mut state = bounds.borrow_mut();
            state.selected = selected;
            let measured = state.relative_selected(axis);
            state.placed = measured.map(|(p, e, _, _)| (p, e));
            measured
        };

        let geometry = target.map(|(to_pos, to_extent, cross_pos, cross_extent)| {
            let pos = spring(
                (base_id.clone(), "slide-pos"),
                to_pos,
                tokens::SPRING_SNAPPY,
                window,
                cx,
            );
            let extent = spring(
                (base_id, "slide-ext"),
                to_extent,
                tokens::SPRING_SNAPPY,
                window,
                cx,
            );
            (pos, extent, cross_pos, cross_extent)
        });

        Self {
            axis,
            bounds,
            view: window.current_view(),
            geometry,
        }
    }

    /// True once bounds have been measured and the spring indicator is rendered.
    /// Callers can render a static fallback highlight on the selected item only
    /// on the very first unmeasured frame (`!track.is_ready()`).
    pub fn is_ready(&self) -> bool {
        self.geometry.is_some()
    }

    /// Current animated `(pos, extent)` relative to the container's origin.
    #[allow(dead_code)]
    pub fn geometry(&self) -> Option<(Pixels, Pixels)> {
        self.geometry.map(|(p, e, _, _)| (p, e))
    }

    /// Attach prepaint measurement to the container that holds both the sliding
    /// indicator and the selectable items. Marks the container `.relative()` so
    /// the measurement canvas and absolute indicator share the exact same origin.
    pub fn observe_container<E: ParentElement + Styled>(&self, element: E) -> E {
        let bounds_rc = self.bounds.clone();
        let axis = self.axis;
        let view = self.view;
        element.relative().on_prepaint(move |bounds, window, _| {
            let needs_notify = {
                let mut state = bounds_rc.borrow_mut();
                state.container = Some(bounds);
                check_realign(&state, axis)
            };
            if needs_notify {
                window.on_next_frame(move |_, cx| cx.notify(view));
            }
        })
    }

    /// Attach prepaint measurement to selectable item `index`.
    /// Marks the item `.relative()` so `on_prepaint`'s absolute canvas measures
    /// this item's own bounds rather than the parent container's bounds.
    pub fn observe_item<E: ParentElement + Styled>(&self, index: usize, element: E) -> E {
        let bounds_rc = self.bounds.clone();
        let axis = self.axis;
        let view = self.view;
        element.relative().on_prepaint(move |bounds, window, _| {
            let needs_notify = {
                let mut state = bounds_rc.borrow_mut();
                state.items.insert(index, bounds);
                state.selected == Some(index) && check_realign(&state, axis)
            };
            if needs_notify {
                window.on_next_frame(move |_, cx| cx.notify(view));
            }
        })
    }

    /// Build a sliding rounded pill positioned behind the items, matching the
    /// exact measured cross-axis bounds of the selected item.
    pub fn pill(
        &self,
        bg: Hsla,
        border: Option<Hsla>,
        radius: Pixels,
    ) -> Option<AnyElement> {
        let (pos, extent, cross_pos, cross_extent) = self.geometry?;
        let base = div()
            .absolute()
            .rounded(radius)
            .bg(bg)
            .when_some(border, |this, color| this.border_1().border_color(color));
        let el = match self.axis {
            SlidingAxis::Horizontal => base
                .left(pos)
                .w(extent)
                .top(cross_pos)
                .h(cross_extent),
            SlidingAxis::Vertical => base
                .top(pos)
                .h(extent)
                .left(cross_pos)
                .w(cross_extent),
        };
        Some(el.into_any_element())
    }

    /// Build a bottom horizontal sliding underline (e.g. Settings sub-tabs).
    pub fn underline(&self, color: Hsla, thickness: Pixels, bottom_offset: Pixels) -> Option<AnyElement> {
        debug_assert_eq!(self.axis, SlidingAxis::Horizontal);
        let (left, width, _, _) = self.geometry?;
        Some(
            div()
                .absolute()
                .left(left)
                .w(width)
                .bottom(bottom_offset)
                .h(thickness)
                .rounded_full()
                .bg(color)
                .into_any_element(),
        )
    }

    /// Build a vertical edge indicator bar (e.g. `ModelPicker` left agent rail).
    pub fn vertical_bar(
        &self,
        color: Hsla,
        thickness: Pixels,
        right_offset: Pixels,
        inset_y: Pixels,
    ) -> Option<AnyElement> {
        debug_assert_eq!(self.axis, SlidingAxis::Vertical);
        let (top, height, _, _) = self.geometry?;
        let bar_h = (height - inset_y * 2.).max(px(4.));
        Some(
            div()
                .absolute()
                .right(right_offset)
                .top(top + inset_y)
                .w(thickness)
                .h(bar_h)
                .rounded_full()
                .bg(color)
                .into_any_element(),
        )
    }
}

fn check_realign(state: &TrackBounds, axis: SlidingAxis) -> bool {
    let Some((pos, extent, _, _)) = state.relative_selected(axis) else {
        return false;
    };
    match state.placed {
        None => true,
        Some((p_pos, p_ext)) => {
            let dp: f32 = (pos - p_pos).into();
            let de: f32 = (extent - p_ext).into();
            dp.abs() > 0.5 || de.abs() > 0.5
        }
    }
}

// ── 2. Auto-measured Animated Collapse / Expand Reveal ──────────────────────

/// Smoothly reveals or collapses unknown-height content using `Presence` + `MotionReveal`.
///
/// Returns `None` once fully collapsed (`PresencePhase::Absent`) so hidden subtrees
/// pay zero layout/paint cost.
pub fn animated_reveal(
    id: impl Into<ElementId>,
    open: bool,
    child: impl FnOnce() -> AnyElement,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let base_id: ElementId = id.into();
    let policy = if open {
        tokens::expand_enter()
    } else {
        tokens::expand_exit()
    };
    let sample = Presence::new(base_id.clone(), open)
        .transition(policy)
        .sample(window, cx);
    if !sample.should_render() {
        return None;
    }

    let progress = sample.progress;
    let slide_y: f32 = tokens::SLIDE_PANEL_Y.into();
    let wrapped = if sample.phase == PresencePhase::Present {
        div().w_full().min_w_0().child(child()).into_any_element()
    } else {
        div()
            .w_full()
            .min_w_0()
            .relative()
            .top(px(slide_y * (1.0 - progress)))
            .opacity(progress)
            .child(child())
            .into_any_element()
    };

    Some(
        MotionReveal::new(
            ElementId::NamedChild(base_id.into(), "reveal".into()),
            progress,
            wrapped,
        )
        .into_any_element(),
    )
}

// ── 3. Smooth Rotating Fold Chevron (0° ↔ 90°) ──────────────────────────────

/// Renders a `ChevronRight` that smoothly rotates to `90°` when `open` is true.
pub fn rotating_chevron(
    id: impl Into<ElementId>,
    open: bool,
    size: Pixels,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let turns = transition(
        (id.into(), "chevron-rot"),
        if open { 0.25_f32 } else { 0.0_f32 },
        tokens::tactile(),
        window,
        cx,
    );
    Icon::new(IconName::ChevronRight)
        .size(size)
        .flex_none()
        .text_color(color)
        .transform(Transformation::rotate(percentage(turns)))
}

// ── 4. Animated Close Button (90° hover X rotate, mymail renderDialogCloseBtn) ─

type ClickCallback = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Unified close button whose `×` icon smoothly rotates 90° on hover.
#[derive(IntoElement)]
pub struct AnimatedCloseButton {
    id: ElementId,
    size: Pixels,
    icon_size: AbsoluteLength,
    on_click: Option<ClickCallback>,
}

impl AnimatedCloseButton {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            size: px(26.),
            icon_size: px(14.).into(),
            on_click: None,
        }
    }

    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    pub fn icon_size(mut self, size: impl Into<AbsoluteLength>) -> Self {
        self.icon_size = size.into();
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for AnimatedCloseButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let hover_id = ElementId::NamedChild(self.id.clone().into(), "close-hover".into());
        let hovered_state = window.use_keyed_state(hover_id, cx, |_, _| false);
        let hovered = *hovered_state.read(cx);

        let rot = transition(
            (self.id.clone(), "close-rot"),
            if hovered { 0.25_f32 } else { 0.0_f32 },
            tokens::tactile(),
            window,
            cx,
        );
        let bg = transition(
            (self.id.clone(), "close-bg"),
            if hovered {
                theme.list_hover
            } else {
                theme.list_hover.opacity(0.0)
            },
            tokens::tactile(),
            window,
            cx,
        );
        let fg = transition(
            (self.id.clone(), "close-fg"),
            if hovered {
                theme.foreground
            } else {
                theme.muted_foreground
            },
            tokens::tactile(),
            window,
            cx,
        );

        let hover_for_cb = hovered_state.clone();
        div()
            .id(self.id)
            .size(self.size)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(bg)
            .cursor_pointer()
            .on_hover(move |is_hovered, _, cx| {
                hover_for_cb.update(cx, |v, cx| {
                    if *v != *is_hovered {
                        *v = *is_hovered;
                        cx.notify();
                    }
                });
            })
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            })
            .child(
                Icon::new(IconName::X)
                    .size(self.icon_size)
                    .text_color(fg)
                    .transform(Transformation::rotate(percentage(rot))),
            )
    }
}

// ── 5. Morphing Action Button (Idle → Pending → Success / Error) ────────────

/// Visual state machine for [`MorphActionButton`] (inspired by `mymail`'s `renderArcActionButton`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ActionState {
    #[default]
    Idle,
    Pending,
    Success(SharedString),
    Error(SharedString),
}

/// Pill button that smoothly morphs background, border, foreground, and icon
/// between `Idle`, `Pending` (mounted spinner only while busy), `Success`, and `Error`.
#[derive(IntoElement)]
pub struct MorphActionButton {
    id: ElementId,
    label: SharedString,
    icon: Option<IconName>,
    state: ActionState,
    disabled: bool,
    primary: bool,
    on_click: Option<ClickCallback>,
}

impl MorphActionButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            state: ActionState::Idle,
            disabled: false,
            primary: false,
            on_click: None,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn state(mut self, state: ActionState) -> Self {
        self.state = state;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn primary(mut self, primary: bool) -> Self {
        self.primary = primary;
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for MorphActionButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let hover_id = ElementId::NamedChild(self.id.clone().into(), "morph-hover".into());
        let hovered_state = window.use_keyed_state(hover_id, cx, |_, _| false);
        let hovered = *hovered_state.read(cx) && !self.disabled && matches!(self.state, ActionState::Idle);

        let (target_bg, target_border, target_fg) = match &self.state {
            ActionState::Idle => {
                if self.primary {
                    let bg = if hovered {
                        theme.primary.opacity(0.9)
                    } else {
                        theme.primary
                    };
                    (bg, bg, theme.primary_foreground)
                } else {
                    let bg = if hovered { theme.list_hover } else { theme.background };
                    (bg, theme.border, theme.foreground)
                }
            }
            ActionState::Pending => (
                theme.muted.opacity(0.65),
                theme.border,
                theme.muted_foreground,
            ),
            ActionState::Success(_) => (
                theme.success.opacity(0.14),
                theme.success.opacity(0.42),
                theme.success,
            ),
            ActionState::Error(_) => (
                theme.danger.opacity(0.12),
                theme.danger.opacity(0.42),
                theme.danger,
            ),
        };

        let bg = transition((self.id.clone(), "morph-bg"), target_bg, tokens::morph_btn(), window, cx);
        let border = transition((self.id.clone(), "morph-border"), target_border, tokens::morph_btn(), window, cx);
        let fg = transition((self.id.clone(), "morph-fg"), target_fg, tokens::morph_btn(), window, cx);

        let text: SharedString = match &self.state {
            ActionState::Idle | ActionState::Pending => self.label.clone(),
            ActionState::Success(msg) | ActionState::Error(msg) => msg.clone(),
        };

        let leading: Option<AnyElement> = match &self.state {
            ActionState::Idle => self
                .icon
                .map(|icon| Icon::new(icon).size(px(14.)).text_color(fg).into_any_element()),
            ActionState::Pending => Some(Spinner::new().xsmall().color(fg).into_any_element()),
            ActionState::Success(_) => Some(
                Icon::new(IconName::CircleCheck)
                    .size(px(14.))
                    .text_color(fg)
                    .into_any_element(),
            ),
            ActionState::Error(_) => Some(
                Icon::new(IconName::CircleAlert)
                    .size(px(14.))
                    .text_color(fg)
                    .into_any_element(),
            ),
        };

        let clickable = !self.disabled && !matches!(self.state, ActionState::Pending);
        let hover_for_cb = hovered_state.clone();

        div()
            .id(self.id)
            .h(px(28.))
            .px(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_size(crate::style::size::TEXT)
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .when(self.disabled, |this| this.opacity(0.5))
            .when(clickable, |this| this.cursor_pointer())
            .on_hover(move |is_hovered, _, cx| {
                hover_for_cb.update(cx, |v, cx| {
                    if *v != *is_hovered {
                        *v = *is_hovered;
                        cx.notify();
                    }
                });
            })
            .when(clickable, |this| {
                this.when_some(self.on_click, |this, handler| {
                    this.on_click(move |event, window, cx| handler(event, window, cx))
                })
            })
            .children(leading)
            .child(div().whitespace_nowrap().child(text))
    }
}

// ── 6. Expanding Action Pill (mymail renderArcExpandingButtonGroup) ─────────

/// Compact icon pill that smoothly expands on hover to reveal its label while
/// keeping the icon anchored on the left (zero horizontal jitter).
/// Supports an optional `confirmed` inline green-check confirmation state.
#[derive(IntoElement)]
pub struct ExpandingPill {
    id: ElementId,
    icon: IconName,
    label: SharedString,
    confirmed: Option<SharedString>,
    collapsed_width: Pixels,
    expanded_width: Pixels,
    on_click: Option<ClickCallback>,
}

impl ExpandingPill {
    pub fn new(
        id: impl Into<ElementId>,
        icon: IconName,
        label: impl Into<SharedString>,
        expanded_width: Pixels,
    ) -> Self {
        Self {
            id: id.into(),
            icon,
            label: label.into(),
            confirmed: None,
            collapsed_width: px(28.),
            expanded_width,
            on_click: None,
        }
    }

    pub fn confirmed(mut self, label: Option<SharedString>) -> Self {
        self.confirmed = label;
        self
    }

    pub fn collapsed_width(mut self, width: Pixels) -> Self {
        self.collapsed_width = width;
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for ExpandingPill {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let hover_id = ElementId::NamedChild(self.id.clone().into(), "exp-hover".into());
        let hovered_state = window.use_keyed_state(hover_id, cx, |_, _| false);
        let hovered = *hovered_state.read(cx);
        let is_confirmed = self.confirmed.is_some();
        let open = hovered || is_confirmed;

        let progress = transition(
            (self.id.clone(), "exp-open"),
            if open { 1.0_f32 } else { 0.0_f32 },
            tokens::expand_btn(),
            window,
            cx,
        );
        let cw: f32 = self.collapsed_width.into();
        let ew: f32 = self.expanded_width.into();
        let width = px(cw + (ew - cw) * progress);

        let target_bg = if is_confirmed {
            theme.success.opacity(0.14)
        } else if hovered {
            theme.list_hover
        } else {
            theme.list_hover.opacity(0.0)
        };
        let target_fg = if is_confirmed {
            theme.success
        } else if hovered {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let bg = transition((self.id.clone(), "exp-bg"), target_bg, tokens::expand_btn(), window, cx);
        let fg = transition((self.id.clone(), "exp-fg"), target_fg, tokens::expand_btn(), window, cx);

        let display_icon = if is_confirmed { IconName::Check } else { self.icon };
        let display_label = self.confirmed.unwrap_or(self.label);
        let slide_x: f32 = tokens::SLIDE_EXPAND_LABEL_X.into();
        let hover_for_cb = hovered_state.clone();

        div()
            .id(self.id)
            .w(width)
            .h(px(28.))
            .flex_none()
            .overflow_hidden()
            .rounded_full()
            .bg(bg)
            .cursor_pointer()
            .flex()
            .items_center()
            .on_hover(move |is_hovered, _, cx| {
                hover_for_cb.update(cx, |v, cx| {
                    if *v != *is_hovered {
                        *v = *is_hovered;
                        cx.notify();
                    }
                });
            })
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            })
            .child(
                div()
                    .w(self.collapsed_width)
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(display_icon).size(px(14.)).text_color(fg)),
            )
            .when(progress > 0.02, |this| {
                this.child(
                    div()
                        .relative()
                        .left(px(slide_x * (1.0 - progress)))
                        .pr(px(10.))
                        .opacity(progress)
                        .text_size(crate::style::size::TEXT)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(display_label),
                )
            })
    }
}

// ── 7. Damped Progress Value (260ms ease-out) ───────────────────────────────

/// Smoothly damps a normalized `0.0..=1.0` progress ratio over `PROGRESS` (260ms).
pub fn damped_progress(
    id: impl Into<ElementId>,
    ratio: f32,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    transition(
        (id.into(), "progress"),
        ratio.clamp(0.0, 1.0),
        tokens::progress(),
        window,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{point, size};

    #[test]
    fn track_bounds_computes_horizontal_and_vertical_relative_rects() {
        let mut state = TrackBounds::default();
        state.container = Some(Bounds::new(point(px(100.), px(50.)), size(px(240.), px(40.))));
        state.items.insert(0, Bounds::new(point(px(104.), px(54.)), size(px(56.), px(32.))));
        state.items.insert(1, Bounds::new(point(px(162.), px(54.)), size(px(64.), px(32.))));
        state.selected = Some(1);

        let h = state.relative_selected(SlidingAxis::Horizontal).unwrap();
        assert_eq!(h, (px(62.), px(64.), px(4.), px(32.)));

        let v = state.relative_selected(SlidingAxis::Vertical).unwrap();
        assert_eq!(v, (px(4.), px(32.), px(62.), px(64.)));
    }

    #[test]
    fn check_realign_stops_once_within_half_pixel_tolerance() {
        let mut state = TrackBounds::default();
        state.container = Some(Bounds::new(point(px(10.), px(20.)), size(px(200.), px(36.))));
        state.items.insert(0, Bounds::new(point(px(14.), px(24.)), size(px(80.), px(28.))));
        state.selected = Some(0);

        // Unplaced initially -> needs one frame to align.
        assert!(check_realign(&state, SlidingAxis::Horizontal));

        // Within 0.5px tolerance -> settled, schedules zero extra frames.
        state.placed = Some((px(4.2), px(79.8)));
        assert!(!check_realign(&state, SlidingAxis::Horizontal));

        // Moved more than 0.5px (e.g. window resized) -> realign.
        state.placed = Some((px(12.0), px(80.0)));
        assert!(check_realign(&state, SlidingAxis::Horizontal));
    }

    #[test]
    fn action_state_defaults_to_idle() {
        assert_eq!(ActionState::default(), ActionState::Idle);
    }
}
