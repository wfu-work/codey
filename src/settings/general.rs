//! General, startup, appearance, and typography settings sections.

use super::*;

impl Settings {
    pub(super) fn render_general(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(panel) = self.agent_panel.upgrade() else {
            return div().into_any_element();
        };
        let language = panel.read(cx).language_preference();
        let language_menu = Button::new("language")
            .outline()
            .app_label(match language {
                Some(language) => language.label().to_string(),
                None => format!("{} ({})", crate::i18n::t("System"), crate::i18n::system_language().label()),
            })
            .dropdown_caret(true)
            .dropdown_menu({
                let weak = panel.downgrade();
                move |mut menu, _, _| {
                    let system = weak.clone();
                    menu = menu
                        .item(
                            crate::style::menu_item(format!(
                                "{} ({})",
                                crate::i18n::t("System"),
                                crate::i18n::system_language().label()
                            ))
                            .checked(language.is_none())
                            .on_click(move |_, _, cx| {
                                system.update(cx, |panel, cx| panel.set_language(None, cx)).ok();
                            }),
                        )
                        .separator();
                    for choice in crate::i18n::Language::ALL {
                        let weak = weak.clone();
                        menu = menu.item(
                            crate::style::menu_item(choice.label())
                                .checked(language == Some(choice))
                                .on_click(move |_, _, cx| {
                                    weak.update(cx, |panel, cx| panel.set_language(Some(choice), cx)).ok();
                                }),
                        );
                    }
                    menu
                }
            });
        let sidebar_layout = panel.read(cx).sidebar_layout();
        let sidebar_tabs = panel.read(cx).sidebar_tabs();
        let enabled_count = sidebar_tabs.enabled_count();
        let theme = cx.theme().clone();
        let layout_card = |id: &'static str,
                           label: &'static str,
                           hint: &'static str,
                           choice: crate::threads::SidebarLayout,
                           preview: AnyElement| {
            let selected = sidebar_layout == choice;
            let weak = panel.downgrade();
            let card_radius = theme.radius_lg;
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .cursor_pointer()
                .child(
                    div()
                        .h(px(80.))
                        .rounded(card_radius)
                        .overflow_hidden()
                        .border(CARD_BORDER)
                        .border_color(if selected { theme.primary } else { theme.border })
                        .child(preview),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(TEXT)
                        .text_color(if selected { theme.foreground } else { theme.foreground.opacity(0.85) })
                        .child(t(label))
                        .when(selected, |this| {
                            this.child(Icon::new(IconName::Check).size(ICON).text_color(theme.primary))
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t(hint)),
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    weak.update(cx, |panel, cx| panel.set_sidebar_layout(choice, cx)).ok();
                    cx.notify();
                }))
        };
        let line = |w: f32, opacity: f32| {
            div()
                .w(px(w))
                .h(px(4.))
                .rounded_full()
                .bg(theme.foreground.opacity(opacity))
        };
        let content_pane = || {
            div()
                .flex_1()
                .h_full()
                .bg(theme.background)
                .p_2()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(line(42., 0.16))
                .child(line(64., 0.08))
                .child(line(52., 0.08))
        };
        let bottom_preview = div()
            .size_full()
            .flex()
            .child(
                div()
                    .w(px(64.))
                    .h_full()
                    .bg(theme.sidebar)
                    .border_r_1()
                    .border_color(theme.sidebar_border)
                    .p_1p5()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(line(32., 0.22))
                    .child(line(44., 0.12))
                    .child(line(38., 0.12))
                    .child(div().flex_1())
                    .child(
                        div()
                            .h(px(12.))
                            .w_full()
                            .px_1()
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.background.opacity(0.8))
                            .flex()
                            .items_center()
                            .justify_around()
                            .child(div().size(px(5.)).rounded_full().bg(theme.primary))
                            .child(div().size(px(4.)).rounded_full().bg(theme.muted_foreground.opacity(0.5)))
                            .child(div().size(px(4.)).rounded_full().bg(theme.muted_foreground.opacity(0.5))),
                    ),
            )
            .child(content_pane())
            .into_any_element();
        let left_preview = div()
            .size_full()
            .flex()
            .child(
                div()
                    .w(px(18.))
                    .h_full()
                    .bg(theme.sidebar)
                    .border_r_1()
                    .border_color(theme.sidebar_border)
                    .py_1p5()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(div().size(px(8.)).rounded(px(2.5)).bg(theme.primary))
                    .child(div().size(px(7.)).rounded(px(2.)).bg(theme.muted_foreground.opacity(0.35)))
                    .child(div().size(px(7.)).rounded(px(2.)).bg(theme.muted_foreground.opacity(0.35)))
                    .child(div().flex_1())
                    .child(div().size(px(6.)).rounded(px(2.)).bg(theme.muted_foreground.opacity(0.3))),
            )
            .child(
                div()
                    .w(px(48.))
                    .h_full()
                    .bg(theme.sidebar)
                    .border_r_1()
                    .border_color(theme.sidebar_border)
                    .p_1p5()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(line(24., 0.22))
                    .child(line(32., 0.12))
                    .child(line(28., 0.12))
                    .child(line(30., 0.12)),
            )
            .child(content_pane())
            .into_any_element();
        let list_preview = div()
            .size_full()
            .flex()
            .child(
                div()
                    .w(px(64.))
                    .h_full()
                    .bg(theme.sidebar)
                    .border_r_1()
                    .border_color(theme.sidebar_border)
                    .p_1p5()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(div().w(px(22.)).h(px(3.)).rounded_full().bg(theme.primary.opacity(0.75)))
                    .child(line(42., 0.14))
                    .child(line(34., 0.10))
                    .child(div().mt(px(3.)).w(px(18.)).h(px(3.)).rounded_full().bg(theme.primary.opacity(0.75)))
                    .child(line(38., 0.14))
                    .child(div().mt(px(3.)).w(px(16.)).h(px(3.)).rounded_full().bg(theme.primary.opacity(0.75)))
                    .child(line(32., 0.14)),
            )
            .child(content_pane())
            .into_any_element();
        let sidebar_layout_section = div()
            .py_2()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(TEXT).child(t("Layout")))
                    .child(
                        div()
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .child(t("Choose where the toolbar appears in the sidebar.")),
                    ),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(3)
                    .gap_3()
                    .child(layout_card(
                        "sidebar-layout-bottom",
                        "Bottom",
                        "Show the toolbar at the bottom",
                        crate::threads::SidebarLayout::Bottom,
                        bottom_preview,
                    ))
                    .child(layout_card(
                        "sidebar-layout-left",
                        "Left",
                        "Show a vertical toolbar on the left",
                        crate::threads::SidebarLayout::Left,
                        left_preview,
                    ))
                    .child(layout_card(
                        "sidebar-layout-list",
                        "Hidden",
                        "Hide the toolbar and show all sections in one list",
                        crate::threads::SidebarLayout::List,
                        list_preview,
                    )),
            );
        let sidebar_toggle = |id: &'static str,
                              label: &'static str,
                              hint: &'static str,
                              tab: crate::agent_panel::SidebarTab,
                              checked: bool| {
            let weak = panel.downgrade();
            Self::row(
                label,
                Some(t(hint).into()),
                Switch::new(id)
                    .checked(checked)
                    .disabled(checked && enabled_count <= 1)
                    .on_click(cx.listener(move |_, enabled: &bool, _, cx| {
                        let enabled = *enabled;
                        weak.update(cx, |panel, cx| panel.set_sidebar_tab_enabled(tab, enabled, cx))
                            .ok();
                        cx.notify();
                    }))
                    .into_any_element(),
                cx,
            )
        };
        let sidebar = Self::card(
            div()
                .child(sidebar_layout_section)
                .child(div().my_2().h(px(1.)).bg(theme.border))
                .child(sidebar_toggle(
                    "sidebar-show-projects",
                    "Projects",
                    "Show project folders and their threads in the sidebar.",
                    crate::agent_panel::SidebarTab::Projects,
                    sidebar_tabs.projects,
                ))
                .child(sidebar_toggle(
                    "sidebar-show-chats",
                    "Chats",
                    "Show standalone chats without a project folder in the sidebar.",
                    crate::agent_panel::SidebarTab::Chats,
                    sidebar_tabs.chats,
                ))
                .child(sidebar_toggle(
                    "sidebar-show-bots",
                    "Bots",
                    "Show Bots in the sidebar and picker. Scheduled tasks keep running when turned off.",
                    crate::agent_panel::SidebarTab::Bots,
                    sidebar_tabs.bots,
                ))
                .child(sidebar_toggle(
                    "sidebar-show-terminal",
                    "Terminal",
                    "Show the Terminal workspace with pages, tabs, and split panes in the sidebar.",
                    crate::agent_panel::SidebarTab::Terminal,
                    sidebar_tabs.terminal,
                )),
            cx,
        );
        let auto_archive_days = panel.read(cx).auto_archive_days();
        let archive_label = |days: Option<u16>| match days {
            None => t("Off").to_string(),
            Some(d) => tf("{days} days", &[("days", d.to_string())]),
        };
        let auto_archive_menu = Button::new("auto-archive-days")
            .outline()
            .app_label(archive_label(auto_archive_days))
            .dropdown_caret(true)
            .dropdown_menu({
                let weak = panel.downgrade();
                move |mut menu, _, _| {
                    for &choice in crate::threads::AUTO_ARCHIVE_PRESETS {
                        let weak = weak.clone();
                        let label = match choice {
                            None => t("Off").to_string(),
                            Some(d) => tf("{days} days", &[("days", d.to_string())]),
                        };
                        menu = menu.item(
                            crate::style::menu_item(label)
                                .checked(auto_archive_days == choice)
                                .on_click(move |_, _, cx| {
                                    weak.update(cx, |panel, cx| panel.set_auto_archive_days(choice, cx)).ok();
                                }),
                        );
                    }
                    menu
                }
            });
        let idle_compaction = panel.read(cx).idle_compaction();
        let idle_compaction_menu = Button::new("idle-compaction")
            .outline()
            .app_label(t(idle_compaction.label()))
            .dropdown_caret(true)
            .dropdown_menu({
                let weak = panel.downgrade();
                move |mut menu, _, _| {
                    for choice in crate::threads::IdleCompaction::ALL {
                        let weak = weak.clone();
                        menu = menu.item(
                            crate::style::menu_item(t(choice.label()))
                                .checked(idle_compaction == choice)
                                .on_click(move |_, _, cx| {
                                    weak.update(cx, |panel, cx| panel.set_idle_compaction(choice, cx)).ok();
                                }),
                        );
                    }
                    menu
                }
            });
        let conversations = Self::card(
            div()
                .child(Self::row(
                    "Auto-archive inactive threads",
                    Some(t("Archive threads with no activity after this long. Sending a message unarchives them.").into()),
                    auto_archive_menu.into_any_element(),
                    cx,
                ))
                .child(Self::row(
                    "Compact idle threads",
                    Some(t("When to compact an idle Claude thread over 200k tokens to avoid re-reading an expired cache.").into()),
                    idle_compaction_menu.into_any_element(),
                    cx,
                )),
            cx,
        );
        let startup = self.render_startup(window, cx);
        let language = Self::row(
            "Language",
            Some(t("Follows the system unless you pick one.").into()),
            language_menu.into_any_element(),
            cx,
        );
        div()
            .child(Self::heading("General", cx))
            .child(Self::card(language, cx))
            .child(div().mt_6().child(Self::heading("Conversations", cx)))
            .child(conversations)
            .child(div().mt_6().child(Self::heading("Toolbar", cx)))
            .child(sidebar)
            .child(startup)
            .into_any_element()
    }

    pub(super) fn render_startup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(state) = &self.device_state else {
            return div().when_some(self.device_error.clone(), |view, err| view.child(Self::error_banner(err, cx)));
        };
        let input = self.port_input.get_or_insert_with(|| cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(state.default_port.to_string());
            if let Some(port) = state.configured_port {
                input.set_value(port.to_string(), window, cx);
            }
            input
        })).clone();
        let port_override = state.port_override;
        let mut hint = t("Leave blank to use the default. Restart the Codey background service to apply changes.").to_string();
        if let Some(port) = state.port {
            hint.push(' ');
            hint.push_str(&tf("Listening on TCP {port}.", &[("port", port.to_string())]));
        }
        let port_control = div().flex().items_center().gap_2()
            .child(div().w(px(96.)).child(Input::new(&input).disabled(port_override.is_some())))
            .child(Button::new("save-device-port").outline().app_label(t("Save"))
                .disabled(port_override.is_some())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let value = input.read(cx).value();
                    let value = value.trim();
                    let port = if value.is_empty() {
                        None
                    } else if let Ok(port) = value.parse::<std::num::NonZeroU16>() {
                        Some(port)
                    } else {
                        this.port_error = Some(t("Enter a port from 1 to 65535.").into());
                        this.port_saved = false;
                        cx.notify();
                        return;
                    };
                    cx.spawn(async move |this, cx| {
                        let result = device_call::<()>("devices.save_port", json!(port)).await;
                        this.update(cx, |this, cx| {
                            this.port_saved = result.is_ok();
                            this.port_error = result.err().map(|err| err.to_string());
                            cx.notify();
                        }).ok();
                    }).detach();
                    cx.notify();
                })))
            .into_any_element();
        let autostart = self.autostart.get_or_insert_with(|| crate::autostart::enabled().map_err(|err| err.to_string()));
        let login = Self::row(
            "Launch Codey at login",
            None,
            Switch::new("launch-at-login")
                .checked(matches!(autostart, Ok(true)))
                .disabled(autostart.is_err())
                .on_click(cx.listener(|this, enabled: &bool, _, cx| {
                    match crate::autostart::set_enabled(*enabled) {
                        Ok(()) => {
                            this.autostart = Some(Ok(*enabled));
                            this.autostart_error = None;
                        }
                        Err(err) => this.autostart_error = Some(err.to_string()),
                    }
                    cx.notify();
                }))
                .into_any_element(),
            cx,
        );
        let background = Self::row(
            "Keep running after closing",
            Some(t("Threads, scheduled tasks and other devices' requests go on without a window. Quit Codey Completely stops it.").into()),
            Switch::new("run-in-background")
                .checked(crate::background::enabled())
                .on_click(cx.listener(|_, enabled: &bool, _, cx| {
                    crate::background::set_enabled(*enabled);
                    crate::set_app_menus(cx);
                    cx.notify();
                }))
                .into_any_element(),
            cx,
        );
        #[cfg(target_os = "macos")]
        let tray_row = Self::row(
            "Show menu bar icon",
            Some(t("Keep a Codey icon in the menu bar for quick access when windows are closed.").into()),
            Switch::new("show-tray-icon")
                .checked(crate::tray::enabled())
                .on_click(cx.listener(|_, enabled: &bool, _, cx| {
                    crate::tray::set_enabled(*enabled, cx);
                    cx.notify();
                }))
                .into_any_element(),
            cx,
        );
        let content = div()
            .child(Self::row("Device connection port", Some(hint), port_control, cx))
            .when(port_override.is_some(), |this| this.child(
                div().text_size(TEXT).child(t("Managed by CODEY_PEER_PORT.")),
            ))
            .when(self.port_saved, |this| this.child(
                div().text_size(TEXT).child(t("Port saved. Restart the Codey background service to apply it.")),
            ))
            .when_some(self.port_error.clone(), |this, err| this.child(Self::error_banner(err, cx)))
            .when_some(state.listen_error.clone(), |this, err| this.child(Self::error_banner(
                format!("{} {err}", t("Could not listen for device connections.")),
                cx,
            )))
            .child(login)
            .child(background);
        #[cfg(target_os = "macos")]
        let content = content.child(tray_row);
        let content = content
            .when_some(
                self.autostart_error.clone().or_else(|| self.autostart.as_ref()?.as_ref().err().cloned()),
                |this, err| this.child(Self::error_banner(err, cx)),
            );
        Self::card(content, cx).mt_4()
    }

    /// A small picture of a theme: sidebar strip, accent dot and text lines.
    pub(super) fn theme_preview(p: &Palette, radius: Pixels) -> impl IntoElement {
        let color = |text: &str| -> Hsla {
            let (r, g, b, a) = themes::parse_color(text).unwrap_or_default();
            Rgba { r, g, b, a }.into()
        };
        let line = |w: f32, c: Hsla| div().w(px(w)).h(px(5.)).rounded_full().bg(c);
        div()
            .size_full()
            .flex()
            .rounded(radius)
            .bg(color(p.bg))
            .child(
                div()
                    .w(relative(0.3))
                    .h_full()
                    .rounded_tl(radius)
                    .rounded_bl(radius)
                    .bg(color(p.sidebar.unwrap_or(p.bg2))),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(div().size(px(7.)).rounded_full().bg(color(p.accent)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(line(72., color(p.fg)))
                            .child(line(56., color(p.fg)))
                            .child(line(40., color(p.fg_dim))),
                    ),
            )
    }

    pub(super) fn render_appearance(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        // Match the full-page content column width when choosing how many previews fit.
        let inset = window_paddings(window);
        let pane_width = (window.viewport_size().width - inset.left - inset.right - px(NAV_WIDTH) - CONTENT_PADDING * 2.)
            .min(CONTENT_MAX_WIDTH);
        let grid_width = pane_width - (CARD_PADDING.to_pixels(window.rem_size()) + px(1.)) * 2.;
        let column_gap = px(20.);
        let columns =
            (((grid_width + column_gap) / (THEME_CARD_MIN_WIDTH + column_gap)) as u16).clamp(1, 3);
        let card_radius = theme.radius_lg;
        let preview_radius = (card_radius - CARD_BORDER).max(px(0.));
        // The theme of the workspace this window shows.
        let current = self.agent_panel.upgrade().map(|p| p.read(cx).theme_choice()).unwrap_or_else(|| style::choice(cx));
        let weak = self.agent_panel.clone();
        let card = |id: &'static str, name: &'static str, preview: AnyElement, selected: bool| {
            let weak = weak.clone();
            div()
                .id(id)
                .flex()
                .flex_col()
                .gap_2()
                .cursor_pointer()
                .child(
                    div()
                        .h(px(108.))
                        .rounded(card_radius)
                        .overflow_hidden()
                        .border(CARD_BORDER)
                        .border_color(if selected { theme.primary } else { theme.border })
                        .child(preview),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(TEXT)
                        .child(name)
                        .when(selected, |this| {
                            this.child(Icon::new(IconName::Check).size(ICON).text_color(theme.primary))
                        }),
                )
                .on_click(move |_, window, cx| {
                    let id = id.to_string();
                    weak.update(cx, |panel, cx| panel.set_theme(id, window, cx)).ok();
                })
        };

        // "System" shows both halves of Codey's own light and dark look.
        let system_preview = div()
            .size_full()
            .flex()
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .rounded_tl(preview_radius)
                    .rounded_bl(preview_radius)
                    .bg(rgb(0xf7f7f8)),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .rounded_tr(preview_radius)
                    .rounded_br(preview_radius)
                    .bg(rgb(0x18181b)),
            )
            .into_any_element();

        let grid = div()
            .py_4()
            .grid()
            .grid_cols(columns)
            .gap_x(column_gap)
            .gap_y(px(22.))
            .child(card("system", t("System"), system_preview, current == "system"))
            .children(THEMES.iter().map(|p| {
                card(
                    p.id,
                    p.name,
                    Self::theme_preview(p, preview_radius).into_any_element(),
                    current == p.id,
                )
            }));
        div()
            .child(Self::heading("Appearance", cx))
            .child(self.render_typography(cx))
            .child(Self::subheading("Theme", cx))
            .child(
                div()
                    .mb_2()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(t("For the workspace this window shows; each keeps its own.")),
            )
            .child(Self::card(grid, cx))
            .into_any_element()
    }

    pub(super) fn render_typography(&self, cx: &App) -> impl IntoElement {
        let typography = style::typography(cx);
        let fonts_panel = self.agent_panel.clone();
        let sizes_panel = self.agent_panel.clone();
        let font_picker = Button::new("appearance-font")
            .w(px(200.))
            .app_label(typography.family.as_deref().unwrap_or(t("System")))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, cx| {
                let selected = style::typography(cx).family;
                let families = cx.text_system().all_font_names().into_iter()
                    .filter(|name| !name.is_empty() && !name.starts_with('.'))
                    .map(Some);
                menu = menu.min_w(px(220.)).max_h(px(360.)).scrollable(true);
                for family in std::iter::once(None).chain(families) {
                    let panel = fonts_panel.clone();
                    let label = family.as_deref().unwrap_or(t("System")).to_owned();
                    menu = menu.item(style::menu_item(label).checked(family == selected)
                        .on_click(move |_, _, cx| {
                            let mut typography = style::typography(cx);
                            typography.family = family.clone();
                            panel.update(cx, |panel, cx| panel.set_typography(typography, cx)).ok();
                        }));
                }
                menu
            });
        let size_picker = Button::new("appearance-text-size")
            .w(px(96.))
            .app_label(format!("{} px", typography.size))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, cx| {
                let selected = style::typography(cx).size;
                for size in style::Typography::SIZES {
                    let panel = sizes_panel.clone();
                    menu = menu.item(style::menu_item(format!("{size} px")).checked(size == selected)
                        .on_click(move |_, _, cx| {
                            let mut typography = style::typography(cx);
                            typography.size = size;
                            panel.update(cx, |panel, cx| panel.set_typography(typography, cx)).ok();
                        }));
                }
                menu
            });

        let motion_pref = crate::motion::preference(cx);
        let motion_picker = Button::new("appearance-motion")
            .w(px(140.))
            .app_label(t(motion_pref.label()))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, cx| {
                let selected = crate::motion::preference(cx);
                for option in crate::motion::MotionPreference::ALL {
                    menu = menu.item(
                        style::menu_item(t(option.label()))
                            .checked(option == selected)
                            .on_click(move |_, _, cx| {
                                crate::motion::set_preference(option, cx);
                            }),
                    );
                }
                menu
            });

        let rows = div()
            .child(Self::row("Font", None, font_picker.into_any_element(), cx))
            .child(Self::row("Text size", None, size_picker.into_any_element(), cx))
            .child(Self::row(
                "Motion",
                Some(t("Control interface transitions and spring animations.").into()),
                motion_picker.into_any_element(),
                cx,
            ));
        div().child(Self::subheading("Typography", cx).mt_0()).child(Self::card(rows, cx))
    }

}
