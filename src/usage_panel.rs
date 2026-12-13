//! Usage & Quotas panel — designed in Codey's native two-pane Settings
//! language: an agent navigation rail on the left (with live quota indicators)
//! and a unified telemetry deck on the right combining live radial quota dials,
//! a stacked activity histogram, cache efficiency, and model/time breakdowns.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    menu::DropdownMenu as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agent_icons::agent_icon,
    agent_panel::AgentPanel,
    i18n::{t, tf},
    style::{
        self, AppButtonStyle as _,
        size::{ICON, TEXT},
    },
    usage::{
        AggregatedUsage, DeviceUsageSnapshot, LimitStatus, LimitWindow, ProviderLimits,
        UsageRange, aggregate_usage, canonical_agent_id, collect_local_snapshot_with_options,
        format_pct, format_reset_countdown, format_tokens_compact, format_usd,
        load_cached_snapshots, save_cached_snapshots, snapshot_from_threads,
    },
};

pub const WIDTH: f32 = 1040.;
pub const HEIGHT: f32 = 720.;
const FRAME_BORDER: Pixels = px(1.);
const NAV_WIDTH: f32 = 232.;
const CONTENT_PADDING: Pixels = px(28.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MetricKind {
    #[default]
    Cost,
    Tokens,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BreakdownKind {
    #[default]
    Model,
    Time,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum DeviceScope {
    #[default]
    All,
    Local,
    Remote(String),
}

pub struct UsagePanel {
    agent_panel: WeakEntity<AgentPanel>,
    /// `None` = Overview (all enabled agents); `Some(id)` = focused agent view.
    selected_agent: Option<String>,
    metric: MetricKind,
    range: UsageRange,
    breakdown: BreakdownKind,
    device_scope: DeviceScope,
    snapshots: Vec<DeviceUsageSnapshot>,
    last_refreshed_at: Option<i64>,
    loading: bool,
    generation: u64,
}

impl UsagePanel {
    pub fn new(agent_panel: &Entity<AgentPanel>, cx: &mut Context<Self>) -> Self {
        cx.observe(agent_panel, |_, _, cx| cx.notify()).detach();
        let cached = load_cached_snapshots();
        Self {
            agent_panel: agent_panel.downgrade(),
            selected_agent: None,
            metric: MetricKind::Cost,
            range: UsageRange::Past24h,
            breakdown: BreakdownKind::Model,
            device_scope: DeviceScope::All,
            snapshots: cached,
            last_refreshed_at: None,
            loading: false,
            generation: 0,
        }
    }

    /// Refresh usage logs and live quota limits from this device and connected devices.
    /// Pass `force = true` when the user clicks Refresh explicitly.
    pub fn refresh(&mut self, force: bool, cx: &mut Context<Self>) {
        // Skip redundant work if the user reopens the modal within 30s of the last refresh.
        let now = chrono::Utc::now().timestamp();
        if !force
            && !self.snapshots.is_empty()
            && self.last_refreshed_at.is_some_and(|ts| now - ts < 30)
        {
            return;
        }
        let Some(panel) = self.agent_panel.upgrade() else {
            return;
        };
        let (local_enabled, local_threads, remote_devices) = {
            let p = panel.read(cx);
            let local_enabled = p.enabled_agents_for(None);
            let threads_ref = p.threads();
            let local_threads: Vec<_> = threads_ref
                .iter()
                .filter(|t| t.machine.is_none())
                .cloned()
                .collect();
            let remote_devices: Vec<(String, String, Vec<String>, Vec<_>)> = p
                .settings_devices()
                .into_iter()
                .map(|(id, name)| {
                    let enabled = p.enabled_agents_for(Some(&id));
                    let rthreads: Vec<_> = threads_ref
                        .iter()
                        .filter(|t| t.machine.as_deref() == Some(id.as_str()))
                        .cloned()
                        .collect();
                    (id, name, enabled, rthreads)
                })
                .collect();
            (local_enabled, local_threads, remote_devices)
        };

        self.loading = true;
        self.generation = self.generation.wrapping_add(1);
        let seq = self.generation;
        cx.notify();

        let (tx, rx) = futures::channel::oneshot::channel();
        crate::agl_bridge::runtime().spawn(async move {
            let local_fut =
                collect_local_snapshot_with_options(local_enabled, local_threads, force);
            let remote_futs = remote_devices.into_iter().map(|(id, name, enabled, threads)| async move {
                match crate::sync::fetch_remote_usage(&id, name.clone(), enabled, force).await {
                    Ok(snap) => snap,
                    Err(_) => snapshot_from_threads(Some(id), name, &threads),
                }
            });
            let (local_snap, remote_snaps) =
                futures::future::join(local_fut, futures::future::join_all(remote_futs)).await;
            let mut all = Vec::with_capacity(1 + remote_snaps.len());
            all.push(local_snap);
            all.extend(remote_snaps);
            save_cached_snapshots(&all);
            let _ = tx.send(all);
        });

        cx.spawn(async move |this, cx| {
            let Ok(snapshots) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.generation != seq {
                    return;
                }
                this.snapshots = snapshots;
                this.last_refreshed_at = Some(chrono::Utc::now().timestamp());
                this.loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn scoped_enabled_agents(&self, cx: &App) -> Vec<String> {
        let Some(panel) = self.agent_panel.upgrade() else {
            return Vec::new();
        };
        let p = panel.read(cx);
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |list: Vec<String>| {
            for a in list {
                let base = canonical_agent_id(&a);
                if seen.insert(base.clone()) {
                    out.push(base);
                }
            }
        };
        match &self.device_scope {
            DeviceScope::Local => push(p.enabled_agents_for(None)),
            DeviceScope::Remote(id) => push(p.enabled_agents_for(Some(id))),
            DeviceScope::All => {
                push(p.enabled_agents_for(None));
                for (id, _) in p.settings_devices() {
                    push(p.enabled_agents_for(Some(&id)));
                }
            }
        }
        out
    }

    fn display_name(&self, agent: &str, cx: &App) -> String {
        let Some(panel) = self.agent_panel.upgrade() else {
            return agent.to_string();
        };
        let machine = match &self.device_scope {
            DeviceScope::Remote(id) => Some(id.as_str()),
            _ => None,
        };
        panel.read(cx).agent_display_name_on(machine, agent)
    }

    fn device_filter_key(&self) -> Option<&str> {
        match &self.device_scope {
            DeviceScope::All => None,
            DeviceScope::Local => Some(""),
            DeviceScope::Remote(id) => Some(id.as_str()),
        }
    }

    fn device_scope_label(&self, cx: &App) -> String {
        match &self.device_scope {
            DeviceScope::All => t("All devices").into(),
            DeviceScope::Local => crate::remote::this_name(),
            DeviceScope::Remote(id) => self
                .agent_panel
                .upgrade()
                .and_then(|p| {
                    p.read(cx)
                        .settings_devices()
                        .into_iter()
                        .find(|(d, _)| d == id)
                        .map(|(_, name)| name)
                })
                .unwrap_or_else(|| id.clone()),
        }
    }

    /// Resolve limits per enabled agent for the current device scope.
    fn scoped_limits(&self, agents: &[String]) -> Vec<(String, Option<String>, ProviderLimits)> {
        let filter_key = self.device_filter_key();
        let relevant_snaps: Vec<&DeviceUsageSnapshot> = self
            .snapshots
            .iter()
            .filter(|s| filter_key.is_none_or(|f| s.device_id.as_deref().unwrap_or("") == f))
            .collect();
        let multi_device = relevant_snaps.len() > 1 && filter_key.is_none();

        let mut out = Vec::new();
        for agent in agents {
            let matching: Vec<(&DeviceUsageSnapshot, &ProviderLimits)> = relevant_snaps
                .iter()
                .filter_map(|s| {
                    s.limits
                        .iter()
                        .find(|l| canonical_agent_id(&l.agent) == *agent)
                        .map(|l| (*s, l))
                })
                .collect();

            let ok_entries: Vec<_> = matching
                .iter()
                .filter(|(_, l)| matches!(l.status, LimitStatus::Ok) && !l.windows.is_empty())
                .copied()
                .collect();

            if !ok_entries.is_empty() {
                if ok_entries.len() == 1 || !multi_device {
                    let (snap, lim) = ok_entries[0];
                    let dev_tag = (multi_device && snap.device_id.is_some())
                        .then(|| snap.device_name.clone());
                    out.push((agent.clone(), dev_tag, lim.clone()));
                } else {
                    for (snap, lim) in ok_entries {
                        out.push((agent.clone(), Some(snap.device_name.clone()), lim.clone()));
                    }
                }
            } else if let Some((_, first)) = matching.first() {
                out.push((agent.clone(), None, (*first).clone()));
            } else {
                out.push((
                    agent.clone(),
                    None,
                    ProviderLimits {
                        agent: agent.clone(),
                        windows: Vec::new(),
                        status: if self.loading {
                            LimitStatus::Unavailable(t("Checking live limits…").into())
                        } else {
                            LimitStatus::Unsupported
                        },
                    },
                ));
            }
        }
        out
    }

    /// Lowest remaining quota % across an agent's active windows (for quick rail indicator).
    fn min_remaining_pct(&self, agent: &str) -> Option<f64> {
        let filter_key = self.device_filter_key();
        self.snapshots
            .iter()
            .filter(|s| filter_key.is_none_or(|f| s.device_id.as_deref().unwrap_or("") == f))
            .flat_map(|s| s.limits.iter())
            .filter(|l| canonical_agent_id(&l.agent) == agent && matches!(l.status, LimitStatus::Ok))
            .flat_map(|l| l.windows.iter())
            .map(|w| w.remaining_pct)
            .reduce(f64::min)
    }

    /// Codey Settings-style surface card (`rounded_xl`, subtle border & tinted fill).
    fn card(content: impl IntoElement, cx: &App) -> Div {
        let theme = cx.theme();
        div()
            .rounded_xl()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.35))
            .child(content)
    }

}

impl Render for UsagePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let max_height = window.viewport_size().height - px(48.);
        let enabled = self.scoped_enabled_agents(cx);

        // If the selected agent was disabled or disappeared under a device filter, return to Overview.
        if let Some(sel) = &self.selected_agent
            && !enabled.iter().any(|a| a == sel)
        {
            self.selected_agent = None;
        }

        let now = chrono::Utc::now().timestamp();
        let all_agg = aggregate_usage(
            &self.snapshots,
            self.device_filter_key(),
            &enabled,
            None,
            self.range,
            now,
        );
        let scoped_agg = match &self.selected_agent {
            None => all_agg.clone(),
            Some(agent) => aggregate_usage(
                &self.snapshots,
                self.device_filter_key(),
                &enabled,
                Some(agent.as_str()),
                self.range,
                now,
            ),
        };

        div()
            .w_full()
            .min_w_0()
            .h(px(HEIGHT))
            .max_h(max_height)
            .flex()
            .text_color(theme.foreground)
            .rounded(theme.radius_lg)
            .border(FRAME_BORDER)
            .border_color(theme.border)
            .overflow_hidden()
            .bg(theme.background)
            .child(self.render_nav(&enabled, &all_agg, window, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        div()
                            .id("usage-content")
                            .size_full()
                            .overflow_y_scroll()
                            .px(CONTENT_PADDING)
                            .py_6()
                            .child({
                                use crate::motion::MotionExt as _;
                                let section_key: SharedString = match &self.selected_agent {
                                    None => "usage-section-overview".into(),
                                    Some(agent) => format!("usage-section-{agent}").into(),
                                };
                                div()
                                    .w_full()
                                    .child(self.render_content(&enabled, &scoped_agg, window, cx))
                                    .enter_slide_x(section_key, crate::motion::tokens::SLIDE_CONTENT_X)
                            }),
                    )
                    .child(
                        // Matches Settings' floating top-right close button with 90° hover rotation
                        div().absolute().top(px(14.)).right(px(14.)).child(
                            crate::motion::AnimatedCloseButton::new("close-usage")
                                .size(px(28.))
                                .icon_size(ICON)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                    ),
            )
    }
}

mod charts;
mod nav;
mod painters;
mod quotas;

use painters::{
    agent_accent, nice_axis_max, paint_radial_gauge, paint_segmented_capsule,
    paint_stacked_histogram, quota_status_color,
};
