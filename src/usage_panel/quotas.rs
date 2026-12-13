//! Live subscription quota cards and radial dial tiles.

use super::*;

impl UsagePanel {
    // ---- Section 1: Live Quotas (Radial Arc Gauge Tiles) --------------------

    pub(super) fn render_quota_deck(
        &self,
        limits: &[(String, Option<String>, ProviderLimits)],
        now: i64,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let single_agent = self.selected_agent.is_some();

        // Flatten active windows into radial dial tiles, keeping providers with
        // live windows first.
        let mut tiles: Vec<AnyElement> = Vec::new();
        let mut unsupported_agents: Vec<(String, String)> = Vec::new();

        for (agent, dev_tag, lim) in limits {
            let name = self.display_name(agent, cx);
            if !lim.windows.is_empty() {
                for w in &lim.windows {
                    tiles.push(
                        self.render_quota_dial_tile(
                            agent,
                            &name,
                            dev_tag.as_deref(),
                            w,
                            now,
                            dark,
                            !single_agent,
                            window,
                            cx,
                        )
                        .into_any_element(),
                    );
                }
            } else {
                let reason = match &lim.status {
                    LimitStatus::Unavailable(msg) => msg.clone(),
                    LimitStatus::Unsupported => {
                        t("Live rate-limit quotas are not reported by this provider.").into()
                    }
                    LimitStatus::Ok => t("No active rate-limit window.").into(),
                };
                unsupported_agents.push((agent.clone(), reason));
            }
        }

        let section_header = div()
            .mb(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .child(t("Live quotas")),
            )
            .when(self.loading, |el| {
                el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.muted_foreground)
                        .child(t("Updating…")),
                )
            });

        // Arrange dial tiles in crisp 2-column rows.
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut iter = tiles.into_iter();
        while let Some(first) = iter.next() {
            let second = iter.next();
            rows.push(
                div()
                    .flex()
                    .items_stretch()
                    .gap(px(10.))
                    .child(div().flex_1().min_w_0().child(first))
                    .child(match second {
                        Some(el) => div().flex_1().min_w_0().child(el),
                        None => div().flex_1().min_w_0(),
                    })
                    .into_any_element(),
            );
        }

        // For focused single-agent view with no live quota, show one clean status card;
        // on Overview, show compact muted chips for enabled agents without live quota APIs
        // only if there are any tiles, or a full calm card if none have live quotas.
        let unsupported_block = if unsupported_agents.is_empty() {
            None
        } else if single_agent || rows.is_empty() {
            let mut items = Vec::new();
            for (agent, reason) in unsupported_agents {
                let name = self.display_name(&agent, cx);
                items.push(
                    div()
                        .py(px(10.))
                        .px(px(14.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(agent_icon(&agent, px(16.), cx))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(name),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(theme.muted_foreground)
                                .child(reason),
                        ),
                );
            }
            Some(Self::card(div().flex().flex_col().children(items), cx).into_any_element())
        } else {
            // Compact quiet footer note listing enabled agents that don't publish live quota windows.
            let names: Vec<String> = unsupported_agents
                .iter()
                .map(|(a, _)| self.display_name(a, cx))
                .collect();
            Some(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.5))
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::Info).size(px(12.)).flex_none())
                    .child(tf(
                        "No live quota API for {agents} — token & cost usage is tracked below.",
                        &[("agents", names.join(", "))],
                    ))
                    .into_any_element(),
            )
        };

        div()
            .flex()
            .flex_col()
            .child(section_header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .children(rows)
                    .children(unsupported_block),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_quota_dial_tile(
        &self,
        agent: &str,
        agent_name: &str,
        device_tag: Option<&str>,
        w: &LimitWindow,
        now: i64,
        dark: bool,
        clickable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let remaining = w.remaining_pct.clamp(0.0, 100.0);
        let expected = w.expected_remaining_pct(now);
        let arc_color = quota_status_color(remaining, &theme);
        let track_color = theme.foreground.opacity(if dark { 0.12 } else { 0.08 });
        let pace_color = theme.foreground.opacity(0.75);

        let reset_raw = format_reset_countdown(w.resets_at, now);
        let is_now = reset_raw == "resets now";
        let reset_label = if is_now {
            t("resets now").to_string()
        } else {
            reset_raw
        };

        let pace_badge: Option<(String, Hsla)> = match expected {
            Some(exp) => {
                let delta = remaining - exp;
                if remaining <= 12.0 {
                    Some((t("Low quota").into(), theme.danger))
                } else if delta < -10.0 {
                    Some((t("Fast burn").into(), theme.warning))
                } else {
                    Some((t("On pace").into(), theme.success))
                }
            }
            None if remaining >= 99.5 => Some((t("Quota available").into(), theme.success)),
            None => None,
        };

        let agent_id = agent.to_string();
        let tile_id = SharedString::from(format!("usage-dial-{agent}-{}", w.label));
        let damped_remaining = crate::motion::damped_progress(
            SharedString::from(format!("usage-dial-prog-{tile_id}")),
            (remaining / 100.0) as f32,
            window,
            cx,
        );

        div()
            .id(tile_id)
            .rounded_xl()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.35))
            .px(px(14.))
            .py(px(12.))
            .flex()
            .items_center()
            .gap(px(14.))
            .when(clickable, |el| {
                el.cursor_pointer()
                    .hover(|h| h.bg(theme.list_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_agent = Some(agent_id.clone());
                        cx.notify();
                    }))
            })
            .child(
                // Signature radial arc gauge (48x48)
                div()
                    .relative()
                    .size(px(48.))
                    .flex_none()
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, _| {
                                paint_radial_gauge(
                                    bounds,
                                    damped_remaining,
                                    expected.map(|e| (e / 100.0) as f32),
                                    arc_color,
                                    track_color,
                                    pace_color,
                                    window,
                                );
                            },
                        )
                        .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(format!("{:.0}%", remaining.round())),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(agent_icon(agent, px(14.), cx))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(format!("{agent_name} · {}", w.label)),
                            )
                            .when_some(device_tag, |el, dev| {
                                el.child(
                                    div()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(theme.secondary)
                                        .text_size(px(10.5))
                                        .text_color(theme.muted_foreground)
                                        .child(dev.to_string()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(11.5))
                            .when_some(pace_badge, |el, (label, color)| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .text_color(color)
                                        .child(div().size(px(5.)).rounded_full().bg(color))
                                        .child(label),
                                )
                            })
                            .when(!reset_label.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .font_family(theme.mono_font_family.clone())
                                        .text_color(theme.muted_foreground)
                                        .when(!is_now, |r| {
                                            r.child(Icon::new(IconName::RotateCw).size(px(10.5)))
                                        })
                                        .child(reset_label),
                                )
                            })
                            .when_some(w.extra.clone(), |el, extra| {
                                el.child(style::with_tooltip(
                                    div()
                                        .id(SharedString::from(format!("usage-credits-{agent}-{}", w.label)))
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .font_family(theme.mono_font_family.clone())
                                        .text_color(theme.muted_foreground)
                                        .child(tf("{n} credits", &[("n", extra)])),
                                    t("Extra credits available after hitting the included plan limit."),
                                ))
                            }),
                    ),
            )
    }

}
