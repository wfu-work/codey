//! GPUI terminal grid rendering and ANSI / 256-color palette resolution.

use super::*;

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        // A terminal lays text out in a grid, so it needs a monospace font.
        let font = font(theme.mono_font_family.clone());
        let font_size = theme.mono_font_size;
        let cell_height = line_height(font_size);
        let font_id = window.text_system().resolve_font(&font);
        let cell_width = ['M', 'W', 'm', '@'].into_iter()
            .filter_map(|ch| window.text_system().advance(font_id, font_size, ch).ok())
            .fold(font_size * 0.55, |width, advance| width.max(advance.width));

        self.link_modifier_down = super::input::link_modifier_active(&window.modifiers());
        let link_active = self.link_modifier_down;
        let (bg_spans, segments, cursor) = self.visible_cells(&font, link_active, cx);
        let mouse_reporting = self.term.lock().mode().intersects(TermMode::MOUSE_MODE);
        let link_cursor = self.hovered_link.is_some() && link_active;
        let hovered_hint = self.hovered_link.as_ref().and_then(|link| {
            let &(first_row, first_col, _) = link.spans.first()?;
            let &(last_row, _, _) = link.spans.last()?;
            Some((first_row, last_row, first_col, link.url.clone()))
        });
        let device_label = self
            .machine
            .as_deref()
            .map(crate::surfaces::preview::device_display_name);
        let focused = self.focus_handle.is_focused(window);
        let view = cx.entity();
        let view_for_input = view.clone();
        let focus_handle_for_input = self.focus_handle.clone();
        let marked_text = self.marked_text.clone();
        let fallback_cursor = (focused && !marked_text.is_empty())
            .then(|| cursor.map(|(r, c, _)| (r, c)).unwrap_or_else(|| self.cursor_grid_position()));

        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(theme.background)
            .p(px(PADDING))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::clear))
            .on_action(cx.listener(Self::send_tab))
            .on_action(cx.listener(Self::send_shift_tab))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_hover(cx.listener(Self::on_hover))
            .on_drop(cx.listener(Self::on_drop_paths))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .cursor(if link_cursor {
                CursorStyle::PointingHand
            } else if mouse_reporting {
                CursorStyle::Arrow
            } else {
                CursorStyle::IBeam
            })
            .child(
                div()
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .font_family(font.family.clone())
                    .text_size(font_size)
                    .line_height(cell_height)
                    .text_color(theme.foreground)
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                view.update(cx, |this, cx| this.set_bounds(bounds, cell_width, cell_height, cx))
                            },
                            move |bounds, _, window, cx| {
                                window.handle_input(
                                    &focus_handle_for_input,
                                    ElementInputHandler::new(bounds, view_for_input.clone()),
                                    cx,
                                );
                                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                                    // Pass 1: paint merged horizontal background spans.
                                    for span in bg_spans {
                                        let origin = bounds.origin + point(
                                            cell_width * span.start_col as f32,
                                            cell_height * span.row as f32,
                                        );
                                        let width = cell_width * span.width_in_cells;
                                        window.paint_quad(fill(
                                            Bounds::new(origin, size(width, cell_height)),
                                            span.color,
                                        ));
                                    }
                                    // Pass 2: paint row-batched segments (with force_width = cell_width
                                    // hitting GPUI's LineLayoutCache) and centered wide/combining cells.
                                    for seg in segments {
                                        let origin = bounds.origin + point(
                                            cell_width * seg.start_col as f32,
                                            cell_height * seg.row as f32,
                                        );
                                        if let Some(width_in_cells) = seg.single_cell_width {
                                            let width = cell_width * width_in_cells;
                                            let line = window.text_system().shape_line(
                                                seg.text,
                                                font_size,
                                                &seg.runs,
                                                None,
                                            );
                                            let _ = line.paint(
                                                origin,
                                                cell_height,
                                                TextAlign::Center,
                                                Some(width),
                                                window,
                                                cx,
                                            );
                                        } else {
                                            let line = window.text_system().shape_line(
                                                seg.text,
                                                font_size,
                                                &seg.runs,
                                                Some(cell_width),
                                            );
                                            let _ = line.paint(
                                                origin,
                                                cell_height,
                                                TextAlign::Left,
                                                None,
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                });
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .when_some(cursor, |this, (row, col, shape)| {
                        let left = cell_width * col as f32;
                        let top = cell_height * row as f32;
                        let cursor = div().absolute().left(left).top(top);
                        let cursor = match (shape, focused) {
                            (_, false) => cursor
                                .w(cell_width)
                                .h(cell_height)
                                .border_1()
                                .border_color(theme.caret),
                            (CursorShape::Beam, _) => {
                                cursor.w(px(2.)).h(cell_height).bg(theme.caret)
                            }
                            (CursorShape::Underline, _) => cursor
                                .top(top + cell_height - px(2.))
                                .w(cell_width)
                                .h(px(2.))
                                .bg(theme.caret),
                            _ => cursor
                                .w(cell_width)
                                .h(cell_height)
                                .bg(theme.caret.opacity(0.6)),
                        };
                        this.child(cursor)
                    })
                    .when_some(fallback_cursor, |this, (row, col)| {
                        let left = cell_width * col as f32;
                        let top = cell_height * row as f32;
                        this.child(
                            div()
                                .absolute()
                                .left(left)
                                .top(top)
                                .h(cell_height)
                                .bg(theme.background)
                                .text_color(theme.foreground)
                                .border_b_1()
                                .border_color(theme.caret)
                                .whitespace_nowrap()
                                .child(marked_text),
                        )
                    })
                    .when_some(hovered_hint, |this, (first_row, last_row, first_col, url)| {
                        let hint_height = px(24.);
                        let gap = px(4.);
                        let top = if first_row > 0 {
                            (cell_height * first_row as f32 - hint_height - gap).max(px(2.))
                        } else {
                            cell_height * (last_row + 1) as f32 + gap
                        };
                        let max_left = (self.bounds.size.width - px(260.)).max(px(0.));
                        let left = (cell_width * first_col as f32).min(max_left);
                        let action_label = if cfg!(target_os = "macos") {
                            crate::i18n::t("⌘ + Click to open in Browser")
                        } else {
                            crate::i18n::t("Ctrl + Click to open in Browser")
                        };
                        this.child(
                            div()
                                .absolute()
                                .left(left)
                                .top(top)
                                .h(hint_height)
                                .max_w(px(420.))
                                .px_2()
                                .rounded(px(6.))
                                .bg(theme.popover)
                                .border_1()
                                .border_color(if link_active { theme.primary.opacity(0.6) } else { theme.border })
                                .shadow_md()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .font_family(theme.font_family.clone())
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .child(
                                    div()
                                        .flex_none()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if link_active { theme.primary } else { theme.foreground })
                                        .child(action_label),
                                )
                                .when_some(device_label.clone(), |pill, device| {
                                    pill.child(
                                        div()
                                            .flex_none()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("· {device}")),
                                    )
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme.muted_foreground)
                                        .child(url),
                                ),
                        )
                    })
                    .when(self.reconnecting && !self.exited, |this| {
                        this.child(
                            div()
                                .absolute()
                                .bottom_1()
                                .right_2()
                                .px_2()
                                .py(px(2.))
                                .rounded(px(6.))
                                .bg(theme.popover.opacity(0.92))
                                .border_1()
                                .border_color(theme.warning.opacity(0.45))
                                .font_family(theme.font_family.clone())
                                .text_size(px(11.))
                                .line_height(px(15.))
                                .text_color(theme.warning)
                                .child(crate::i18n::t("Reconnecting…")),
                        )
                    })
                    .when(self.exited, |this| {
                        this.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .right_0()
                                .px_2()
                                .text_color(theme.muted_foreground)
                                .child(crate::i18n::t("[process exited]")),
                        )
                    }),
            )
    }
}

pub(super) fn rgb_to_hsla(color: Rgb) -> Hsla {
    Rgba {
        r: color.r as f32 / 255.,
        g: color.g as f32 / 255.,
        b: color.b as f32 / 255.,
        a: 1.,
    }
    .into()
}

pub(super) fn resolve_color(color: AnsiColor, colors: &Colors, foreground: bool) -> Hsla {
    let index = match color {
        AnsiColor::Spec(rgb) => return rgb_to_hsla(rgb),
        AnsiColor::Indexed(index) => index as usize,
        AnsiColor::Named(named) => {
            let named = match named {
                NamedColor::Foreground if !foreground => NamedColor::Background,
                other => other,
            };
            named as usize
        }
    };
    rgb_to_hsla(colors[index].unwrap_or_else(|| default_rgb(index)))
}

/// A VS Code–like dark palette, followed by the xterm 256-color cube.
pub(super) fn default_rgb(index: usize) -> Rgb {
    const ANSI: [(u8, u8, u8); 16] = [
        (0x00, 0x00, 0x00),
        (0xcd, 0x31, 0x31),
        (0x0d, 0xbc, 0x79),
        (0xe5, 0xe5, 0x10),
        (0x24, 0x72, 0xc8),
        (0xbc, 0x3f, 0xbc),
        (0x11, 0xa8, 0xcd),
        (0xe5, 0xe5, 0xe5),
        (0x66, 0x66, 0x66),
        (0xf1, 0x4c, 0x4c),
        (0x23, 0xd1, 0x8b),
        (0xf5, 0xf5, 0x43),
        (0x3b, 0x8e, 0xea),
        (0xd6, 0x70, 0xd6),
        (0x29, 0xb8, 0xdb),
        (0xff, 0xff, 0xff),
    ];
    let (r, g, b) = match index {
        0..=15 => crate::style::ansi(index).unwrap_or(ANSI[index]),
        16..=231 => {
            let i = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { (v * 40 + 55) as u8 };
            (level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        232..=255 => {
            let v = (8 + (index - 232) * 10) as u8;
            (v, v, v)
        }
        i if i == NamedColor::Foreground as usize => (0xcc, 0xcc, 0xcc),
        i if i == NamedColor::Background as usize => (0x1e, 0x1e, 0x1e),
        i if i == NamedColor::Cursor as usize => (0xcc, 0xcc, 0xcc),
        // Dim and bright variants of the named colors.
        i if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
            let (r, g, b) = ANSI[i - NamedColor::DimBlack as usize];
            ((r as f32 * 0.66) as u8, (g as f32 * 0.66) as u8, (b as f32 * 0.66) as u8)
        }
        i if i == NamedColor::BrightForeground as usize => (0xff, 0xff, 0xff),
        i if i == NamedColor::DimForeground as usize => (0x88, 0x88, 0x88),
        _ => (0xcc, 0xcc, 0xcc),
    };
    Rgb { r, g, b }
}
