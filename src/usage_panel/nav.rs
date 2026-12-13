//! Left navigation rail and main telemetry deck header for the Usage & Quotas panel.

use super::*;

impl UsagePanel {
    // ---- Left Navigation Rail (Codey Settings language) -------------------

    pub(super) fn render_nav(
        &self,
        enabled: &[String],
        all_agg: &AggregatedUsage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let inner_radius = (theme.radius_lg - FRAME_BORDER).max(px(0.));
        let entity = cx.entity().clone();
        let devices = self
            .agent_panel
            .upgrade()
            .map(|p| p.read(cx).settings_devices())
            .unwrap_or_default();
        let current_scope = self.device_scope.clone();
        let scope_label = self.device_scope_label(cx);
        let local_name = crate::remote::this_name();

        let device_picker = Button::new("usage-device-picker")
            .outline()
            .w_full()
            .justify_between()
            .app_icon(IconName::Monitor)
            .app_label(scope_label)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                let e = entity.clone();
                menu = menu.item(
                    style::menu_item(t("All devices"))
                        .checked(current_scope == DeviceScope::All)
                        .on_click(move |_, _, cx| {
                            e.update(cx, |this, cx| {
                                this.device_scope = DeviceScope::All;
                                cx.notify();
                            });
                        }),
                );
                let e = entity.clone();
                menu = menu.item(
                    style::menu_item_with_badge(local_name.clone(), t("This device"))
                        .checked(current_scope == DeviceScope::Local)
                        .on_click(move |_, _, cx| {
                            e.update(cx, |this, cx| {
                                this.device_scope = DeviceScope::Local;
                                cx.notify();
                            });
                        }),
                );
                for (id, name) in &devices {
                    let e = entity.clone();
                    let id_clone = id.clone();
                    let checked = current_scope == DeviceScope::Remote(id.clone());
                    menu = menu.item(
                        style::menu_item(name.clone())
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                e.update(cx, |this, cx| {
                                    this.device_scope = DeviceScope::Remote(id_clone.clone());
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });

        let overview_selected = self.selected_agent.is_none();
        let overview_item = div()
            .id("usage-nav-overview")
            .h(px(36.))
            .px_2()
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded_lg()
            .text_size(TEXT)
            .cursor_pointer()
            .when(overview_selected, |el| el.bg(theme.list_active).font_weight(FontWeight::MEDIUM))
            .when(!overview_selected, |el| el.hover(|h| h.bg(theme.list_hover)))
            .child(
                Icon::new(IconName::LayoutGrid)
                    .size(ICON)
                    .text_color(if overview_selected {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    }),
            )
            .child(t("Overview"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.selected_agent = None;
                cx.notify();
            }));

        let selected_agent_ix = self
            .selected_agent
            .as_deref()
            .and_then(|sel| enabled.iter().position(|a| a == sel));
        let nav_track = crate::motion::SlidingTrack::new(
            "usage-nav-agents-track",
            crate::motion::SlidingAxis::Vertical,
            selected_agent_ix,
            window,
            cx,
        );
        let nav_ready = nav_track.is_ready();

        let mut agent_items = Vec::with_capacity(enabled.len());
        for (ix, agent) in enabled.iter().enumerate() {
            let selected = self.selected_agent.as_deref() == Some(agent.as_str());
            let name = self.display_name(agent, cx);
            let min_rem = self.min_remaining_pct(agent);
            let summary = all_agg.providers.iter().find(|p| p.agent == *agent);
            let spend_or_tokens = match summary {
                Some(p) if p.cost.total() > 0.0 => format_usd(p.cost.total()),
                Some(p) if p.total_tokens() > 0 => format_tokens_compact(p.total_tokens()),
                _ => "—".into(),
            };
            let quota_badge = min_rem.map(|pct| {
                let color = quota_status_color(pct, &theme);
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded_full()
                    .bg(color.opacity(0.14))
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .child(format!("{:.0}%", pct.round()))
            });

            let agent_id = agent.clone();
            agent_items.push(
                nav_track.observe_item(
                    ix,
                    div()
                        .id(SharedString::from(format!("usage-nav-{agent}")))
                        .px_2()
                        .py(px(7.))
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .rounded_lg()
                        .cursor_pointer()
                        .when(selected && !nav_ready, |el| el.bg(theme.list_active))
                        .when(!selected, |el| el.hover(|h| h.bg(theme.list_hover)))
                        .child(agent_icon(agent, px(18.), cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.))
                                        .when(selected, |el| el.font_weight(FontWeight::MEDIUM))
                                        .text_color(theme.foreground)
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_size(px(11.))
                                        .text_color(theme.muted_foreground)
                                        .child(spend_or_tokens),
                                ),
                        )
                        .children(quota_badge)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_agent = Some(agent_id.clone());
                            cx.notify();
                        })),
                ),
            );
        }

        let sessions_label = if all_agg.total_sessions == 1 {
            t("1 session").to_string()
        } else {
            tf("{n} sessions", &[("n", all_agg.total_sessions.to_string())])
        };

        div()
            .w(px(NAV_WIDTH))
            .flex_none()
            .h_full()
            .px_4()
            .py_6()
            .flex()
            .flex_col()
            .rounded_tl(inner_radius)
            .rounded_bl(inner_radius)
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(
                div()
                    .px_2()
                    .pb_3()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(t("Usage")),
            )
            .child(div().pb_4().child(device_picker))
            .child(overview_item)
            .child(
                div()
                    .px_2()
                    .pt_5()
                    .pb_2()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(t("Enabled agents")),
            )
            .child(
                div()
                    .id("usage-nav-agents")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        nav_track.observe_container(
                            div()
                                .relative()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .children(nav_track.pill(theme.list_active, None, px(8.)))
                                .children(agent_items),
                        ),
                    ),
            )
            .child(
                // Compact telemetry footer pinned at bottom of rail
                div()
                    .mt_3()
                    .pt_3()
                    .px_2()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.75))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.muted_foreground)
                            .child(tf(
                                "Total · {range}",
                                &[("range", t(self.range.label()).to_string())],
                            )),
                    )
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(format_usd(all_agg.total_cost.total())),
                    )
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(11.5))
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{} · {}",
                                format_tokens_compact(all_agg.total_tokens),
                                sessions_label
                            )),
                    ),
            )
    }

    // ---- Main Telemetry Deck ------------------------------------------------

    pub(super) fn render_content(
        &self,
        enabled: &[String],
        agg: &AggregatedUsage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        let now = chrono::Utc::now().timestamp();

        let focused_agents: Vec<String> = match &self.selected_agent {
            Some(id) => vec![id.clone()],
            None => enabled.to_vec(),
        };
        let limits = self.scoped_limits(&focused_agents);

        let page_title = match &self.selected_agent {
            Some(id) => self.display_name(id, cx),
            None => t("Overview").into(),
        };

        let range_selected_ix = UsageRange::ALL.iter().position(|&r| r == self.range);
        let range_track = crate::motion::SlidingTrack::new(
            "usage-range-track",
            crate::motion::SlidingAxis::Horizontal,
            range_selected_ix,
            window,
            cx,
        );
        let range_ready = range_track.is_ready();

        let range_bar = range_track.observe_container(
            div()
                .relative()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(2.))
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary.opacity(0.4))
                .children(range_track.pill(theme.background, None, px(6.)))
                .children(UsageRange::ALL.into_iter().enumerate().map(|(ix, range)| {
                    let active = self.range == range;
                    range_track.observe_item(
                        ix,
                        div()
                            .id(SharedString::from(format!("usage-r-{}", range.label())))
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(6.))
                            .text_size(px(12.))
                            .cursor_pointer()
                            .when(active && !range_ready, |el| el.bg(theme.background))
                            .when(active, |el| {
                                el.font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                            })
                            .when(!active, |el| {
                                el.text_color(theme.muted_foreground)
                                    .hover(|h| h.text_color(theme.foreground))
                            })
                            .child(t(range.label()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.range = range;
                                cx.notify();
                            })),
                    )
                })),
        );

        let top_header = div()
            .mb_5()
            .pr(px(34.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .min_w_0()
                    .when_some(self.selected_agent.as_deref(), |el, agent| {
                        el.child(agent_icon(agent, px(22.), cx))
                    })
                    .child(
                        div()
                            .truncate()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(page_title),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_none()
                    .child(range_bar)
                    .child({
                        use crate::motion::MotionIconExt as _;
                        let icon_el: AnyElement = if self.loading {
                            gpui_kit::component::spinner::Spinner::new().xsmall().into_any_element()
                        } else {
                            Icon::new(IconName::RefreshCw)
                                .size(ICON)
                                .bounded_spin("usage-refresh-spin", self.generation)
                        };
                        Button::new("usage-refresh")
                            .ghost()
                            .small()
                            .text_color(if self.loading {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .child(icon_el)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(true, cx)))
                            .app_tooltip(t("Refresh"))
                    }),
            );

        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(top_header)
            .child(self.render_quota_deck(&limits, now, dark, window, cx))
            .child(self.render_activity_card(agg, dark, cx))
            .child(self.render_breakdown_card(agg, dark, window, cx))
    }

}
