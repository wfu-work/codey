//! Activity histogram card, cache efficiency breakdown, and model/time tables.

use super::*;

impl UsagePanel {
    // ---- Section 2: Activity Histogram + Cache & Token Efficiency -----------

    pub(super) fn render_activity_card(
        &self,
        agg: &AggregatedUsage,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let cost_mode = self.metric == MetricKind::Cost;
        let n = agg.buckets.len().max(1);

        // Build stacked columns: one Vec<(Hsla, f64)> per time bucket.
        let active_providers: Vec<(&str, Hsla)> = agg
            .providers
            .iter()
            .filter(|p| {
                if cost_mode {
                    p.cost.total() > 0.0
                } else {
                    p.total_tokens() > 0
                }
            })
            .map(|p| (p.agent.as_str(), agent_accent(&p.agent, dark)))
            .collect();

        let mut columns: Vec<Vec<(Hsla, f64)>> = vec![Vec::new(); n];
        let mut max_col = 0.0f64;
        for (idx, col) in columns.iter_mut().enumerate() {
            let mut sum = 0.0f64;
            for p in &agg.providers {
                let val = if cost_mode {
                    p.cost_series.get(idx).copied().unwrap_or(0.0)
                } else {
                    p.token_series.get(idx).copied().unwrap_or(0) as f64
                };
                if val > 0.0 {
                    col.push((agent_accent(&p.agent, dark), val));
                    sum += val;
                }
            }
            if sum > max_col {
                max_col = sum;
            }
        }

        let y_max = nice_axis_max(max_col, cost_mode);
        let fmt_y = |v: f64| -> String {
            if v <= 0.0 {
                "0".into()
            } else if cost_mode {
                format_usd(v)
            } else {
                format_tokens_compact(v.round() as u64)
            }
        };

        let x_left = agg.buckets.first().map(|b| b.short_label.clone()).unwrap_or_default();
        let x_mid = agg
            .buckets
            .get(agg.buckets.len() / 2)
            .map(|b| b.short_label.clone())
            .unwrap_or_default();
        let x_right = agg.buckets.last().map(|b| b.short_label.clone()).unwrap_or_default();

        let headline = if cost_mode {
            format_usd(agg.total_cost.total())
        } else {
            format_tokens_compact(agg.total_tokens)
        };
        let sessions_label = if agg.total_sessions == 1 {
            t("1 session").to_string()
        } else {
            tf("{n} sessions", &[("n", agg.total_sessions.to_string())])
        };

        let metric_toggle = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background.opacity(0.6))
            .children([(MetricKind::Cost, "Cost"), (MetricKind::Tokens, "Tokens")].into_iter().map(
                |(kind, label)| {
                    let active = self.metric == kind;
                    div()
                        .id(SharedString::from(format!("usage-m-{label}")))
                        .px(px(9.))
                        .py(px(2.))
                        .rounded(px(5.))
                        .text_size(px(12.))
                        .cursor_pointer()
                        .when(active, |el| {
                            el.bg(theme.list_active)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                        })
                        .when(!active, |el| {
                            el.text_color(theme.muted_foreground)
                                .hover(|h| h.text_color(theme.foreground))
                        })
                        .child(t(label))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.metric = kind;
                            cx.notify();
                        }))
                },
            ));

        let legend_chips: Vec<AnyElement> = active_providers
            .iter()
            .map(|(agent, color)| {
                let name = self.display_name(agent, cx);
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(px(11.5))
                    .text_color(theme.muted_foreground)
                    .child(div().size(px(7.)).rounded(px(2.)).bg(*color))
                    .child(name)
                    .into_any_element()
            })
            .collect();

        // Cache hit rate + token mix
        let total_in = agg
            .uncached_input
            .saturating_add(agg.cached_input)
            .saturating_add(agg.cache_write);
        let hit_rate = if total_in > 0 {
            (agg.cached_input as f64 / total_in as f64) * 100.0
        } else {
            0.0
        };
        let uncached_all = agg.uncached_input.saturating_add(agg.cache_write);

        let c_cached = theme.primary;
        let c_uncached = theme.foreground.opacity(0.55);
        let c_output = theme.warning;
        let mix_sum = agg.total_tokens.max(1) as f32;
        let mix_segs: Vec<(f32, Hsla)> = [
            (agg.cached_input as f32 / mix_sum, c_cached),
            (uncached_all as f32 / mix_sum, c_uncached),
            (agg.output as f32 / mix_sum, c_output),
        ]
        .into_iter()
        .filter(|(f, _)| *f > 0.0)
        .collect();

        let grid_color = theme.border.opacity(if dark { 0.55 } else { 0.7 });
        let empty_bar_color = theme.foreground.opacity(if dark { 0.05 } else { 0.04 });
        let track_color = theme.border.opacity(0.6);

        let chart_title = if self.range.is_hourly() {
            t("Hourly activity")
        } else {
            t("Daily activity")
        };

        Self::card(
            div()
                .flex()
                .flex_col()
                .child(
                    // Card top header: title + headline metric + legend + Cost/Tokens toggle
                    div()
                        .px(px(18.))
                        .pt(px(16.))
                        .pb(px(12.))
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_baseline()
                                        .gap(px(10.))
                                        .child(
                                            div()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_size(px(24.))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(theme.foreground)
                                                .child(headline),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(theme.muted_foreground)
                                                .child(sessions_label),
                                        )
                                        .when(cost_mode, |el| {
                                            el.child(style::with_tooltip(
                                                div()
                                                    .id("usage-estimate-tip")
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(3.))
                                                    .text_size(px(11.5))
                                                    .text_color(theme.muted_foreground)
                                                    .child(t("API estimate"))
                                                    .child(Icon::new(IconName::Info).size(px(11.5))),
                                                t("Estimated from public API token rates. Actual billing may differ under subscriptions."),
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(12.))
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(theme.muted_foreground)
                                                .child(chart_title),
                                        )
                                        .children(legend_chips),
                                ),
                        )
                        .child(metric_toggle),
                )
                .child(
                    // Stacked vertical bar histogram
                    div()
                        .px(px(18.))
                        .pb(px(14.))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_stretch()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .w(px(46.))
                                        .h(px(148.))
                                        .flex_none()
                                        .flex()
                                        .flex_col()
                                        .justify_between()
                                        .items_end()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_size(px(10.5))
                                        .text_color(theme.muted_foreground)
                                        .child(fmt_y(y_max))
                                        .child(fmt_y(y_max / 2.0))
                                        .child("0"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(148.))
                                        .child(
                                            canvas(
                                                |_, _, _| (),
                                                move |bounds, (), window, _| {
                                                    paint_stacked_histogram(
                                                        bounds,
                                                        &columns,
                                                        y_max,
                                                        grid_color,
                                                        empty_bar_color,
                                                        window,
                                                    );
                                                },
                                            )
                                            .size_full(),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .ml(px(56.))
                                .mt(px(6.))
                                .flex()
                                .items_center()
                                .justify_between()
                                .font_family(theme.mono_font_family.clone())
                                .text_size(px(10.5))
                                .text_color(theme.muted_foreground)
                                .child(x_left)
                                .child(x_mid)
                                .child(x_right),
                        ),
                )
                .child(
                    // Integrated telemetry footer: Token Mix + Cache Efficiency & Savings
                    div()
                        .px(px(18.))
                        .py(px(14.))
                        .border_t_1()
                        .border_color(theme.border.opacity(0.7))
                        .flex()
                        .items_center()
                        .gap(px(20.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(7.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.foreground)
                                                .child(t("Token mix")),
                                        )
                                        .child(
                                            div()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_size(px(11.5))
                                                .text_color(theme.muted_foreground)
                                                .child(tf(
                                                    "Cache hit {pct}",
                                                    &[("pct", format_pct(hit_rate))],
                                                )),
                                        ),
                                )
                                .child(
                                    div().h(px(6.)).w_full().child(
                                        canvas(
                                            |_, _, _| (),
                                            move |bounds, (), window, _| {
                                                paint_segmented_capsule(
                                                    bounds,
                                                    &mix_segs,
                                                    track_color,
                                                    window,
                                                );
                                            },
                                        )
                                        .size_full(),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(12.))
                                        .text_size(px(11.5))
                                        .child(mix_legend_item(
                                            c_cached,
                                            t("Cached"),
                                            format_tokens_compact(agg.cached_input),
                                            &theme,
                                        ))
                                        .child(mix_legend_item(
                                            c_uncached,
                                            t("Uncached"),
                                            format_tokens_compact(uncached_all),
                                            &theme,
                                        ))
                                        .child(mix_legend_item(
                                            c_output,
                                            t("Output"),
                                            format_tokens_compact(agg.output),
                                            &theme,
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .w(px(1.))
                                .h(px(46.))
                                .bg(theme.border.opacity(0.75))
                                .flex_none(),
                        )
                        .child(
                            div()
                                .w(px(172.))
                                .flex_none()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme.muted_foreground)
                                        .child(t("Cache savings")),
                                )
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_size(px(18.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.success)
                                        .child(format_usd(agg.total_cost.cache_savings)),
                                )
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_size(px(11.))
                                        .text_color(theme.muted_foreground)
                                        .child(tf(
                                            "Total {tokens} tokens",
                                            &[("tokens", format_tokens_compact(agg.total_tokens))],
                                        )),
                                ),
                        ),
                ),
            cx,
        )
    }

    // ---- Section 3: Models / Timeline Breakdown Card ------------------------

    pub(super) fn render_breakdown_card(
        &self,
        agg: &AggregatedUsage,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let cost_mode = self.metric == MetricKind::Cost;
        let time_label = if agg.range.is_hourly() { "By hour" } else { "By day" };

        let breakdown_items = [
            (BreakdownKind::Model, "By model"),
            (BreakdownKind::Time, time_label),
        ];
        let bd_selected = breakdown_items.iter().position(|(k, _)| *k == self.breakdown);
        let bd_track = crate::motion::SlidingTrack::new(
            "usage-bd-track",
            crate::motion::SlidingAxis::Horizontal,
            bd_selected,
            window,
            cx,
        );
        let bd_ready = bd_track.is_ready();

        let toggle = bd_track.observe_container(
            div()
                .relative()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(2.))
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background.opacity(0.6))
                .children(bd_track.pill(theme.list_active, None, px(5.)))
                .children(breakdown_items.into_iter().enumerate().map(|(ix, (kind, label))| {
                    let active = self.breakdown == kind;
                    bd_track.observe_item(
                        ix,
                        div()
                            .id(SharedString::from(format!("usage-bd-{label}")))
                            .px(px(9.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .text_size(px(12.))
                            .cursor_pointer()
                            .when(active && !bd_ready, |el| el.bg(theme.list_active))
                            .when(active, |el| {
                                el.font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                            })
                            .when(!active, |el| {
                                el.text_color(theme.muted_foreground)
                                    .hover(|h| h.text_color(theme.foreground))
                            })
                            .child(t(label))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.breakdown = kind;
                                cx.notify();
                            })),
                    )
                })),
        );

        struct Row {
            agent: Option<String>,
            label: String,
            cost: Option<f64>,
            share: f64,
            tokens: u64,
            accent: Hsla,
        }

        let rows: Vec<Row> = match self.breakdown {
            BreakdownKind::Model => {
                let mut models = agg.models.clone();
                if cost_mode {
                    models.sort_by(|a, b| {
                        b.cost
                            .unwrap_or(-1.0)
                            .partial_cmp(&a.cost.unwrap_or(-1.0))
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| b.tokens.cmp(&a.tokens))
                    });
                } else {
                    models.sort_by_key(|a| std::cmp::Reverse(a.tokens));
                }
                models
                    .into_iter()
                    .map(|m| {
                        let share = if cost_mode {
                            if agg.total_cost.total() > 0.0 {
                                (m.cost.unwrap_or(0.0) / agg.total_cost.total()) * 100.0
                            } else {
                                0.0
                            }
                        } else if agg.total_tokens > 0 {
                            (m.tokens as f64 / agg.total_tokens as f64) * 100.0
                        } else {
                            0.0
                        };
                        let accent = agent_accent(&m.agent, dark);
                        Row {
                            agent: Some(m.agent),
                            label: m.model,
                            cost: m.cost,
                            share,
                            tokens: m.tokens,
                            accent,
                        }
                    })
                    .collect()
            }
            BreakdownKind::Time => agg
                .buckets
                .iter()
                .rev()
                .filter(|b| b.tokens > 0 || b.cost > 0.0)
                .map(|b| {
                    let share = if cost_mode {
                        if agg.total_cost.total() > 0.0 {
                            (b.cost / agg.total_cost.total()) * 100.0
                        } else {
                            0.0
                        }
                    } else if agg.total_tokens > 0 {
                        (b.tokens as f64 / agg.total_tokens as f64) * 100.0
                    } else {
                        0.0
                    };
                    Row {
                        agent: None,
                        label: b.label.clone(),
                        cost: Some(b.cost),
                        share,
                        tokens: b.tokens,
                        accent: theme.primary,
                    }
                })
                .collect(),
        };

        let body = if rows.is_empty() {
            div()
                .py(px(26.))
                .flex()
                .justify_center()
                .text_size(px(12.5))
                .text_color(theme.muted_foreground)
                .child(if self.loading {
                    t("Loading usage data…")
                } else {
                    t("No usage recorded in this period.")
                })
                .into_any_element()
        } else {
            let max_share = rows.iter().map(|r| r.share).fold(0.0f64, f64::max).max(1.0);
            let track = theme.foreground.opacity(if dark { 0.10 } else { 0.07 });
            let total_rows = rows.len();
            div()
                .flex()
                .flex_col()
                .children(rows.into_iter().enumerate().map(|(i, row)| {
                    let target_frac = (row.share / max_share).clamp(0.03, 1.0) as f32;
                    let frac = crate::motion::damped_progress(("usage-share", i), target_frac, window, cx);
                    let accent = row.accent;
                    let is_last = i + 1 == total_rows;
                    let cost_el = match row.cost {
                        Some(c) => div()
                            .w(px(82.))
                            .text_right()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(format_usd(c))
                            .into_any_element(),
                        None => div()
                            .w(px(82.))
                            .text_right()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(t("Unpriced"))
                            .into_any_element(),
                    };
                    div()
                        .px(px(18.))
                        .py(px(10.))
                        .when(!is_last, |el| {
                            el.border_b_1().border_color(theme.border.opacity(0.55))
                        })
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .when_some(row.agent.as_deref(), |el, a| {
                                    el.child(agent_icon(a, px(16.), cx))
                                })
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(row.label),
                                ),
                        )
                        .child(
                            // Compact right-side proportional meter pill + share %
                            div()
                                .w(px(124.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div().flex_1().h(px(5.)).child(
                                        canvas(
                                            |_, _, _| (),
                                            move |bounds, (), window, _| {
                                                window.paint_quad(
                                                    fill(bounds, track).corner_radii(px(2.5)),
                                                );
                                                let w = (bounds.size.width * frac).max(px(4.));
                                                let bar = Bounds {
                                                    origin: bounds.origin,
                                                    size: size(w, bounds.size.height),
                                                };
                                                window.paint_quad(
                                                    fill(bar, accent).corner_radii(px(2.5)),
                                                );
                                            },
                                        )
                                        .size_full(),
                                    ),
                                )
                                .child(
                                    div()
                                        .w(px(42.))
                                        .text_right()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_size(px(11.5))
                                        .text_color(theme.muted_foreground)
                                        .child(format_pct(row.share)),
                                ),
                        )
                        .child(
                            div()
                                .w(px(68.))
                                .text_right()
                                .font_family(theme.mono_font_family.clone())
                                .text_size(px(12.5))
                                .text_color(theme.foreground)
                                .child(format_tokens_compact(row.tokens)),
                        )
                        .child(cost_el)
                }))
                .into_any_element()
        };

        Self::card(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(px(18.))
                        .py(px(12.))
                        .border_b_1()
                        .border_color(theme.border.opacity(0.75))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(t("Breakdown")),
                        )
                        .child(toggle),
                )
                .child(body),
            cx,
        )
    }
}

fn mix_legend_item(color: Hsla, label: &'static str, value: String, theme: &gpui_kit::component::Theme) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .child(div().size(px(7.)).rounded(px(2.)).bg(color))
        .child(div().text_color(theme.muted_foreground).child(label))
        .child(
            div()
                .font_family(theme.mono_font_family.clone())
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(value),
        )
}
