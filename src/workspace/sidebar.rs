//! Window controls, sidebar navigation rail, upgrade banners, and sidebar footer.

use super::*;

impl Workspace {
    /// Close, minimize and maximize, where macOS puts its traffic lights:
    /// Linux and Windows leave them to a window that draws its own title bar.
    pub(super) fn render_window_buttons(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let active = window.is_window_active();
        let supported = window.window_controls();
        let windows = cfg!(target_os = "windows");
        let button = |id: &'static str, color: u32, area: WindowControlArea| {
            div()
                .id(id)
                .size(px(12.))
                .flex_none()
                .rounded_full()
                .cursor_pointer()
                .bg(if active { rgb(color).into() } else { theme.border })
                .hover(|this| this.opacity(0.75))
                // A press here is for the button, not a drag of the window.
                .occlude()
                // Windows presses these itself once told which is which.
                .when(windows, |this| this.window_control_area(area))
                .when(!windows, |this| {
                    this.on_click(move |_, window, _| match area {
                        WindowControlArea::Close => window.remove_window(),
                        WindowControlArea::Min => window.minimize_window(),
                        _ => window.zoom_window(),
                    })
                })
        };
        div()
            .id("window-buttons")
            .absolute()
            .top_0()
            .left_0()
            .h(layout::HEADER)
            .w(px(TRAFFIC_LIGHTS_WIDTH))
            .pt(layout::HEADER_TOP_INSET)
            .pl(px(14.))
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            // The room around the buttons drags the window, under them so
            // that each button answers for itself.
            .child(
                div()
                    .id("window-buttons-drag")
                    .absolute()
                    .inset_0()
                    .when(windows, |this| this.window_control_area(WindowControlArea::Drag))
                    .when(!windows, |this| {
                        this.on_mouse_down(MouseButton::Left, |event, window, _| {
                            if event.click_count == 2 {
                                window.zoom_window();
                            }
                        })
                    }),
            )
            .child(button("window-close", 0xff5f57, WindowControlArea::Close))
            .when(supported.minimize, |this| this.child(button("window-minimize", 0xfebc2e, WindowControlArea::Min)))
            .when(supported.maximize, |this| this.child(button("window-maximize", 0x28c840, WindowControlArea::Max)))
    }

    /// The main window's way into its editor window.
    pub(super) fn render_editor_button(&self, id: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        chrome_button(id)
            .child(Icon::new(IconName::SquareCode).size(ICON))
            .on_click(cx.listener(|this, _, window, cx| this.open_editor(&OpenEditor, window, cx)))
            .app_tooltip(t("Open Editor Window (⌘E)"))
    }

    pub(super) fn render_sidebar(
        &mut self,
        reserve_window_buttons: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sidebar_layout = if self.mode == Mode::Agent {
            self.agent_panel.read(cx).sidebar_layout()
        } else {
            SidebarLayout::Bottom
        };
        let terminal_mode = self.is_terminal_mode(cx);
        let show_terminal_sidebar = terminal_mode && sidebar_layout != SidebarLayout::List;
        let content = if show_terminal_sidebar {
            self.terminal_workspace.update(cx, |tw, cx| tw.render_sidebar(cx))
        } else {
            match self.mode {
                Mode::Agent => crate::panel_views::cached(self.sidebar_view.clone()).into_any_element(),
                Mode::Editor => self.file_tree.clone().into_any_element(),
            }
        };
        // Beside the window buttons: the workspace menu, as in Termany. The
        // sidebar, back and forward buttons sit at the left of the tab strip.
        let header: AnyElement = match self.mode {
            Mode::Agent => self.agent_panel.update(cx, |panel, cx| panel.render_workspace_switcher(cx)),
            Mode::Editor => div()
                .flex()
                .items_center()
                .child(
                    chrome_button("hide-sidebar")
                        .child(crate::icons::sidebar().size(ICON))
                        .text_color(theme.muted_foreground)
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(&ToggleSidebar, window, cx)))
                        .app_tooltip(t("Hide Sidebar (⌘B)")),
                )
                .into_any_element(),
        };
        let body = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().min_w_0().child(content));

        let sidebar = div()
            .size_full().min_w_0().flex().flex_col().bg(theme.sidebar)
            .child(
                div()
                    .h(layout::HEADER).flex_none().flex().items_center()
                    .gap(layout::SPACE_1)
                    .pt(layout::HEADER_TOP_INSET)
                    .pl(if reserve_window_buttons { px(TRAFFIC_LIGHTS_WIDTH) } else { layout::SIDEBAR_INSET })
                    .pr(layout::SIDEBAR_INSET)
                    .child(div().flex_1().min_w_0().child(header))
                    .when(self.mode == Mode::Agent, |this| {
                        this.child(
                            chrome_button("sidebar-search")
                                .child(crate::icons::search().size(ICON))
                                .text_color(theme.muted_foreground)
                                .accessibility_label(t("Search"))
                                .on_click(cx.listener(|this, _, window, cx| this.search(&Search, window, cx)))
                                .app_tooltip(t("Search")),
                        )
                    })
                    .when(self.mode == Mode::Editor, |this| this.child(Self::drag_region("sidebar-drag"))),
            );

        if self.mode != Mode::Agent {
            return sidebar.child(body);
        }

        match sidebar_layout {
            SidebarLayout::Bottom => sidebar.child(body).child(self.render_sidebar_footer(window, cx)),
            SidebarLayout::Left => sidebar.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar_left_rail(window, cx))
                    .child(body),
            ),
            SidebarLayout::List => sidebar.child(body).child(self.render_sidebar_list_footer(cx)),
        }
    }

    pub(super) fn render_service_upgrade_banner(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.mode != Mode::Agent {
            return None;
        }
        let pending = cx
            .try_global::<crate::desktop_core::ServiceUpgradeStatus>()
            .and_then(|s| s.0.clone())?;
        let theme = cx.theme().clone();
        let message = if pending.switching {
            crate::i18n::tf(
                "Switching background service to v{version}…",
                &[("version", pending.target_version.clone())],
            )
        } else {
            crate::i18n::tf(
                "Updated to v{version}. The background service will switch automatically after active tasks finish.",
                &[("version", pending.target_version.clone())],
            )
        };
        Some(
            div()
                .flex_none()
                .px(layout::SPACE_4)
                .py(px(7.))
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.secondary.opacity(0.45))
                .flex()
                .items_center()
                .justify_between()
                .gap(layout::SPACE_3)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_2)
                        .min_w_0()
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .child(
                            Icon::new(IconName::RefreshCw)
                                .size(ICON)
                                .flex_none()
                                .text_color(theme.primary),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(message),
                        ),
                )
                .when(!pending.switching, |this| {
                    this.child(
                        gpui_kit::component::Sizable::xsmall(
                            Button::new("restart-service-now")
                                .outline()
                                .app_label(t("Restart Now"))
                                .on_click(|_, _, cx| crate::hub_view::restart_service_now(cx)),
                        )
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn render_update_button(&self, version: String, rounded: Pixels, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let size = crate::style::size::icon_pixels(cx);
        let badge = size + px(5.);
        let icon_size = size * 0.72;
        let fg = theme.foreground;
        let bg = theme.background;
        chrome_button("install-update")
            .rounded(rounded)
            .accessibility_label(crate::i18n::tf("Update to v{version}", &[("version", version.clone())]))
            .child(
                div()
                    .relative()
                    .size(layout::CONTROL)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .absolute()
                            .rounded_full()
                            .with_animation(
                                "install-update-pulse",
                                Animation::new(std::time::Duration::from_millis(2200)).repeat(),
                                move |ring, delta| {
                                    let t = (delta / 0.65).min(1.0);
                                    let ease = 1.0 - (1.0 - t).powi(2);
                                    let ring_size = badge + px(6. * ease);
                                    ring.size(ring_size).bg(fg.opacity((1.0 - ease) * 0.30))
                                },
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .size(badge)
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(fg)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::Download).size(icon_size).text_color(bg))
                                    .with_animation(
                                        "install-update-nudge",
                                        Animation::new(std::time::Duration::from_millis(2200)).repeat(),
                                        |el, delta| {
                                            let nudge = if delta < 0.45 {
                                                ((delta / 0.45) * std::f32::consts::PI).sin() * 1.4
                                            } else {
                                                0.0
                                            };
                                            el.mt(px(nudge))
                                        },
                                    ),
                            ),
                    ),
            )
            .on_click(|_, _, cx| crate::updater::check(cx))
            .app_tooltip(crate::i18n::tf("Update to v{version}", &[("version", version)]))
    }

    pub(super) fn select_sidebar_tab(&mut self, target: SidebarTab, window: &mut Window, cx: &mut Context<Self>) {
        if target == SidebarTab::Terminal {
            self.enter_terminal_mode(window, cx);
        } else {
            let was_terminal = self.is_terminal_mode(cx);
            self.agent_panel.update(cx, |panel, cx| panel.set_sidebar_tab(target, cx));
            if was_terminal {
                self.sync_surfaces(window, cx);
            }
            cx.notify();
        }
    }

    /// Vertical icon rail on the left edge of the sidebar (`SidebarLayout::Left`).
    pub(super) fn render_sidebar_left_rail(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let panel = self.agent_panel.read(cx);
        let current = panel.sidebar_tab();
        let show_projects = panel.is_sidebar_tab_visible(SidebarTab::Projects);
        let show_chats = panel.is_sidebar_tab_visible(SidebarTab::Chats);
        let show_bots = panel.is_sidebar_tab_visible(SidebarTab::Bots);
        let show_terminal = panel.is_sidebar_tab_visible(SidebarTab::Terminal);
        let projects_badge = panel.sidebar_tab_badge(SidebarTab::Projects);
        let chats_badge = panel.sidebar_tab_badge(SidebarTab::Chats);
        let bots_badge = panel.sidebar_tab_badge(SidebarTab::Bots);
        let terminal_badge = (self.terminal_workspace.read(cx).has_running_terminals(), false);
        let update = cx
            .try_global::<crate::updater::AvailableUpdate>()
            .and_then(|update| update.0.clone())
            .filter(|_| self.mode == Mode::Agent);

        let mut visible_tabs: Vec<(&'static str, &'static str, Icon, SidebarTab, (bool, bool))> = Vec::with_capacity(4);
        if show_projects {
            visible_tabs.push(("sidebar-projects", "Projects", Icon::new(IconName::FolderCode), SidebarTab::Projects, projects_badge));
        }
        if show_chats {
            visible_tabs.push(("sidebar-chats", "Chats", crate::icons::chat(), SidebarTab::Chats, chats_badge));
        }
        if show_bots {
            visible_tabs.push(("sidebar-bots", "Bots", crate::icons::bot(), SidebarTab::Bots, bots_badge));
        }
        if show_terminal {
            visible_tabs.push(("sidebar-terminal", "Terminal", crate::icons::terminal(), SidebarTab::Terminal, terminal_badge));
        }
        let selected_ix = visible_tabs.iter().position(|(_, _, _, target, _)| *target == current);
        let track = crate::motion::SlidingTrack::new(
            "sidebar-rail-track",
            crate::motion::SlidingAxis::Vertical,
            selected_ix,
            window,
            cx,
        );
        let pill_ready = track.is_ready();

        let rail_items = track.observe_container(
            div()
                .relative()
                .flex()
                .flex_col()
                .items_center()
                .gap(layout::SPACE_2)
                .children(track.pill(theme.list_active, Some(theme.border), px(10.)))
                .children(visible_tabs.into_iter().enumerate().map(|(ix, (id, title, icon, target, (running, unread)))| {
                    let selected = current == target;
                    let icon_el = div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon.size(ICON))
                        .when(!selected && (running || unread), |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .top(px(-3.))
                                    .right(px(-4.))
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(if running { theme.success } else { theme.primary }),
                            )
                        });
                    let btn = chrome_button(id)
                        .w(px(34.))
                        .h(px(34.))
                        .rounded(px(10.))
                        .child(icon_el)
                        .text_color(theme.muted_foreground)
                        .when(selected && !pill_ready, |button| {
                            button
                                .custom(ButtonCustomVariant::new(cx).active(theme.list_active))
                                .border_1()
                                .border_color(theme.border)
                                .text_color(theme.foreground)
                        })
                        .when(selected && pill_ready, |button| {
                            button
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .color(gpui_kit::transparent_black())
                                        .hover(gpui_kit::transparent_black())
                                        .active(gpui_kit::transparent_black()),
                                )
                                .text_color(theme.foreground)
                        })
                        .selected(selected)
                        .toggled(selected)
                        .accessibility_label(t(title))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_sidebar_tab(target, window, cx);
                        }))
                        .app_tooltip(t(title));
                    track.observe_item(ix, div().child(btn))
                })),
        );

        div()
            .w(LEFT_RAIL_WIDTH)
            .flex_none()
            .h_full()
            .pt(layout::SPACE_3)
            .pb(layout::SPACE_3)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .flex()
            .flex_col()
            .items_center()
            .gap(layout::SPACE_2)
            .child(rail_items)
            .child(div().flex_1())
            .child(div().w(px(20.)).h(px(1.)).bg(theme.sidebar_border))
            .when_some(update, |this, version| {
                this.child(self.render_update_button(version, px(10.), cx))
            })
            .child(
                chrome_button("open-settings")
                    .w(px(34.))
                    .h(px(34.))
                    .rounded(px(10.))
                    .text_color(theme.muted_foreground)
                    .app_icon(IconName::Settings)
                    .accessibility_label(t("Settings"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(&OpenSettings, window, cx)))
                    .app_tooltip(t("Settings (⌘,)")),
            )
    }

    /// Minimal footer for the tabbar-free unified List layout: just Settings (and update badge).
    pub(super) fn render_sidebar_list_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let update = cx
            .try_global::<crate::updater::AvailableUpdate>()
            .and_then(|update| update.0.clone())
            .filter(|_| self.mode == Mode::Agent);

        div()
            .flex_none()
            .px(layout::SIDEBAR_INSET)
            .py(layout::SPACE_2)
            .border_t_1()
            .border_color(theme.sidebar_border)
            .flex()
            .items_center()
            .gap(layout::SPACE_1)
            .child(
                div()
                    .id("open-settings")
                    .flex_1()
                    .min_w_0()
                    .h(layout::SIDEBAR_NAV_ROW)
                    .px(layout::SIDEBAR_ROW_INSET)
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_2)
                    .rounded(layout::RADIUS)
                    .cursor_pointer()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .hover(|this| this.bg(theme.list_hover).text_color(theme.foreground))
                    .child(Icon::new(IconName::Settings).size(ICON).flex_none())
                    .child(t("Settings"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(&OpenSettings, window, cx))),
            )
            .when_some(update, |this, version| {
                this.child(self.render_update_button(version, layout::RADIUS, cx))
            })
    }

    /// Bottom pill navigation in the Agent sidebar: Projects / Chats / Bots
    /// on the left, Settings (and the optional app update) on the right.
    pub(super) fn render_sidebar_footer(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let panel = self.agent_panel.read(cx);
        let current = panel.sidebar_tab();
        let show_projects = panel.is_sidebar_tab_visible(SidebarTab::Projects);
        let show_chats = panel.is_sidebar_tab_visible(SidebarTab::Chats);
        let show_bots = panel.is_sidebar_tab_visible(SidebarTab::Bots);
        let show_terminal = panel.is_sidebar_tab_visible(SidebarTab::Terminal);
        let projects_badge = panel.sidebar_tab_badge(SidebarTab::Projects);
        let chats_badge = panel.sidebar_tab_badge(SidebarTab::Chats);
        let bots_badge = panel.sidebar_tab_badge(SidebarTab::Bots);
        let terminal_badge = (self.terminal_workspace.read(cx).has_running_terminals(), false);
        let update = cx
            .try_global::<crate::updater::AvailableUpdate>()
            .and_then(|update| update.0.clone())
            .filter(|_| self.mode == Mode::Agent);

        let mut visible_tabs: Vec<(&'static str, &'static str, Icon, SidebarTab, (bool, bool))> = Vec::with_capacity(4);
        if show_projects {
            visible_tabs.push(("sidebar-projects", "Projects", Icon::new(IconName::FolderCode), SidebarTab::Projects, projects_badge));
        }
        if show_chats {
            visible_tabs.push(("sidebar-chats", "Chats", crate::icons::chat(), SidebarTab::Chats, chats_badge));
        }
        if show_bots {
            visible_tabs.push(("sidebar-bots", "Bots", crate::icons::bot(), SidebarTab::Bots, bots_badge));
        }
        if show_terminal {
            visible_tabs.push(("sidebar-terminal", "Terminal", crate::icons::terminal(), SidebarTab::Terminal, terminal_badge));
        }
        let visible_tab_count = visible_tabs.len();
        let selected_ix = visible_tabs.iter().position(|(_, _, _, target, _)| *target == current);
        let track = crate::motion::SlidingTrack::new(
            "sidebar-dock-track",
            crate::motion::SlidingAxis::Horizontal,
            selected_ix,
            window,
            cx,
        );
        let pill_ready = track.is_ready();

        let pill = || {
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .p_1()
                .rounded_full()
                .border_1()
                .border_color(theme.sidebar_border)
                .bg(theme.foreground.opacity(0.035))
        };

        let dock_pill = track.observe_container(
            pill()
                .relative()
                .flex_1()
                .min_w_0()
                .children(track.pill(theme.list_active, Some(theme.border), layout::CONTROL))
                .children(visible_tabs.into_iter().enumerate().map(|(ix, (id, title, icon, target, (running, unread)))| {
                    let selected = current == target;
                    let icon_el = div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon.size(ICON))
                        .when(!selected && (running || unread), |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .top(px(-2.))
                                    .right(px(-4.))
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(if running { theme.success } else { theme.primary }),
                            )
                        });
                    track.observe_item(
                        ix,
                        div().flex_1().min_w_0().child(
                            chrome_button(id)
                                .w_full()
                                .rounded(layout::CONTROL)
                                .child(icon_el)
                                .text_color(theme.muted_foreground)
                                .when(selected && !pill_ready, |button| {
                                    button
                                        .custom(ButtonCustomVariant::new(cx).active(theme.list_active))
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_color(theme.foreground)
                                })
                                .when(selected && pill_ready, |button| {
                                    button
                                        .custom(
                                            ButtonCustomVariant::new(cx)
                                                .color(gpui_kit::transparent_black())
                                                .hover(gpui_kit::transparent_black())
                                                .active(gpui_kit::transparent_black()),
                                        )
                                        .text_color(theme.foreground)
                                })
                                .selected(selected)
                                .toggled(selected)
                                .accessibility_label(t(title))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_sidebar_tab(target, window, cx);
                                }))
                                .app_tooltip(t(title)),
                        ),
                    )
                })),
        );

        div()
            .h(px(60.))
            .flex_none()
            .px(layout::SPACE_3)
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            .when(visible_tab_count >= 2, |this| this.child(dock_pill))
            .when(visible_tab_count < 2, |this| this.child(div().flex_1()))
            .child(
                pill()
                    .flex_none()
                    .child(
                        chrome_button("open-usage")
                            .rounded(layout::CONTROL)
                            .text_color(theme.muted_foreground)
                            .app_icon(IconName::ChartArea)
                            .accessibility_label(t("Usage"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_usage(&OpenUsage, window, cx)))
                            .app_tooltip(t("Usage (⇧⌘U)")),
                    )
                    .child(
                        chrome_button("open-settings")
                            .rounded(layout::CONTROL)
                            .text_color(theme.muted_foreground)
                            .app_icon(IconName::Settings)
                            .accessibility_label(t("Settings"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_settings(&OpenSettings, window, cx)))
                            .app_tooltip(t("Settings (⌘,)")),
                    )
                    .when_some(update, |this, version| {
                        this.child(self.render_update_button(version, layout::CONTROL, cx))
                    }),
            )
    }

    /// The agent window's tabs, one per open thread, drawn like a browser's:
    /// the active tab takes the page's color and flows into it, with curved
    /// feet; the others sit on the darker strip, split by thin rules.
    /// Type a new title for a tab's thread, in the tab itself.
    pub(super) fn start_tab_rename(&mut self, id: u64, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(title, window, cx);
            input
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        // Enter or leaving the field keeps the title.
        self._rename_subscription = Some(cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_tab_rename(true, cx);
            }
        }));
        self.renaming_tab = Some((id, input));
        cx.notify();
    }

    pub(super) fn finish_tab_rename(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some((id, input)) = self.renaming_tab.take() else { return };
        self._rename_subscription = None;
        if keep {
            let title = input.read(cx).value().to_string();
            self.agent_panel.update(cx, |panel, cx| panel.rename_thread(id, &title, cx));
        }
        cx.notify();
    }

}
