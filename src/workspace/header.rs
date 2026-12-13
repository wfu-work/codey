//! Chat tab strip, project overview header, title bar, and panel dividers.

use super::*;

impl Workspace {
    pub(super) fn render_chat_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        const RADIUS: Pixels = px(8.);
        const RULE_HEIGHT: Pixels = px(14.);
        const TAB_MAX_WIDTH: Pixels = px(220.);
        const TAB_MIN_WIDTH: Pixels = px(120.);
        let theme = cx.theme().clone();
        let (tabs, active) = self.agent_panel.read(cx).tab_items();
        let count = tabs.len();
        if count > 0 {
            let key = (count, active);
            if self.last_chat_tab.get() != Some(key) {
                self.last_chat_tab.set(Some(key));
                if active == 0 {
                    self.chat_tabs_scroll.set_offset(point(px(0.), px(0.)));
                } else {
                    self.chat_tabs_scroll.scroll_to_item(active);
                }
            }
        }
        let closable = count > 1 || self.agent_panel.read(cx).has_open_thread();
        let icon_size = crate::style::size::icon_pixels(cx);
        // Paint only the curve so the strip or adjacent hover shows through.
        let foot = |left: bool| {
            let background = theme.background;
            div()
                .absolute()
                .bottom_0()
                .size(RADIUS)
                .child(
                    canvas(|_, _, _| (), move |bounds, (), window, _| {
                        let bottom_right = bounds.bottom_right();
                        let (outer_x, inner_x) = if left {
                            (bounds.origin.x, bottom_right.x)
                        } else {
                            (bottom_right.x, bounds.origin.x)
                        };
                        let mut path = PathBuilder::fill();
                        path.move_to(point(outer_x, bottom_right.y));
                        path.arc_to(point(RADIUS, RADIUS), px(0.), false, !left, point(inner_x, bounds.origin.y));
                        path.line_to(point(inner_x, bottom_right.y));
                        path.close();
                        if let Ok(path) = path.build() {
                            window.paint_path(path, background);
                        }
                    })
                    .size_full(),
                )
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .flex()
            .items_end()
            // Leave a gap between the sidebar divider and the active tab's foot.
            .pl(layout::SPACE_2)
            .child(
                div()
                    .id("chat-tabs")
                    .min_w_0()
                    .h_full()
                    .px(RADIUS)
                    .flex()
                    .items_end()
                    .overflow_x_scroll()
                    .track_scroll(&self.chat_tabs_scroll)
                    .children(tabs.into_iter().enumerate().map(|(ix, tab)| {
                let selected = ix == active;
                // Rules split two inactive tabs; none touches the active one.
                let rule = ix + 1 < count && !selected && ix + 1 != active;
                let avatar_size = px(22.);
                let chat_avatar = |avatar: AnyElement| {
                    div()
                        .relative()
                        .child(avatar)
                        .when(tab.running, |face| face.child(
                            div().absolute().bottom_0().right_0().size(px(7.)).rounded_full().bg(theme.primary)
                        ))
                        .into_any_element()
                };
                let icon = match &tab.icon {
                    ChatTabIcon::Bot { id, avatar } => chat_avatar(crate::bots::avatar(avatar, id, avatar_size, cx).into_any_element()),
                    ChatTabIcon::Group(id) => chat_avatar(self.agent_panel.read(cx).render_group_avatar(*id, avatar_size, cx)),
                    ChatTabIcon::Agent(_) if tab.running => Icon::new(IconName::LoaderCircle)
                        .size(ICON)
                        .text_color(theme.primary)
                        .with_animation(
                            ("chat-tab-spin", ix),
                            Animation::new(std::time::Duration::from_secs(1)).repeat(),
                            |icon, delta| icon.transform(Transformation::rotate(percentage(delta))),
                        )
                        .into_any_element(),
                    ChatTabIcon::Agent(agent) => crate::agent_icons::agent_icon(agent, icon_size, cx),
                    ChatTabIcon::New => Icon::new(IconName::MessageCirclePlus).size(TAB_ACTION_ICON).into_any_element(),
                };
                let edit_label = match &tab.icon {
                    ChatTabIcon::Bot { .. } => t("Edit bot…"),
                    ChatTabIcon::Group(_) => t("Edit group chat…"),
                    _ => t("Rename"),
                };
                let edit_tab = {
                    let id = tab.id;
                    let title = tab.title.clone();
                    let icon = tab.icon;
                    move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| match &icon {
                        ChatTabIcon::Bot { id, .. } => {
                            this.agent_panel.update(cx, |panel, cx| panel.open_bot_dialog(Some(id.clone()), window, cx));
                        }
                        ChatTabIcon::Group(id) => {
                            this.agent_panel.update(cx, |panel, cx| panel.open_group_dialog(Some(*id), window, cx));
                        }
                        _ => {
                            if let Some(id) = id {
                                this.start_tab_rename(id, title.clone(), window, cx);
                            }
                        }
                    }
                };
                div()
                    .id(("chat-tab", ix))
                    .group("chat-tab")
                    .relative()
                    // Full width until crowded, shrink down to a readable minimum, then scroll horizontally.
                    .w(TAB_MAX_WIDTH)
                    .flex_shrink(1.)
                    .min_w(TAB_MIN_WIDTH)
                    .h_full()
                    .pl_3()
                    .pr_1p5()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_t(RADIUS)
                    .text_size(TEXT)
                    .cursor_pointer()
                    .map(|this| {
                        if selected {
                            this.bg(theme.background)
                                .text_color(theme.foreground)
                                .when(ix == 0, |this| this.child(foot(true).left(-RADIUS)))
                                .when(ix + 1 == count, |this| this.child(foot(false).right(-RADIUS)))
                        } else {
                            // Draw shared corners over the inactive tab's hover fill.
                            this.text_color(theme.muted_foreground)
                                .hover(|this| this.bg(theme.list_hover).text_color(theme.foreground))
                                .when(ix + 1 == active, |this| this.child(foot(true).right_0()))
                                .when(ix == active + 1, |this| this.child(foot(false).left_0()))
                        }
                    })
                    .child(div().flex_none().flex().items_center().child(icon))
                    .child(match (&self.renaming_tab, tab.id) {
                        (Some((renaming, input)), Some(id)) if *renaming == id => div()
                            .flex_1()
                            .min_w_0()
                            // Clicks in the field stay there: the tab would
                            // otherwise take them and move focus away.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            // Esc puts the old title back.
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                if event.keystroke.key == "escape" {
                                    cx.stop_propagation();
                                    this.finish_tab_rename(false, cx);
                                }
                            }))
                            .child(gpui_kit::component::Sizable::small(Input::new(input).text_size(TEXT)))
                            .into_any_element(),
                        _ => div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(tab.title.clone())
                            .into_any_element(),
                    })
                    .when(closable, |this| {
                        this.child(
                            div()
                                .id(("chat-tab-close", ix))
                                .size(px(18.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .text_color(theme.muted_foreground)
                                .hover(|this| this.bg(theme.foreground.opacity(0.1)).text_color(theme.foreground))
                                .child(Icon::new(IconName::X).size(TAB_ACTION_ICON))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.agent_panel.update(cx, |panel, cx| panel.close_tab(Some(ix), window, cx));
                                })),
                        )
                    })
                    .when(rule, |this| {
                        this.child(
                            div()
                                .absolute()
                                .right_0()
                                .top((layout::HEADER - layout::HEADER_TOP_INSET - RULE_HEIGHT) / 2.)
                                .h(RULE_HEIGHT)
                                .w(px(1.))
                                .bg(theme.border)
                                .group_hover("chat-tab", |this| this.invisible()),
                        )
                    })
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                        this.agent_panel.update(cx, |panel, cx| panel.close_tab(Some(ix), window, cx));
                    }))
                    .on_click(cx.listener({
                        let edit_tab = edit_tab.clone();
                        move |this, event: &ClickEvent, window, cx| {
                            this.agent_panel.update(cx, |panel, cx| panel.select_tab(ix, window, cx));
                            if event.click_count() == 2 {
                                edit_tab(this, window, cx);
                            }
                        }
                    }))
                    .context_menu({
                        let workspace = cx.entity().downgrade();
                        let editable = tab.id.is_some();
                        move |menu, window, cx| {
                            let menu_id = workspace
                                .update(cx, |this, cx| this.open_chat_tab_menu(window, cx))
                                .ok();
                            if let Some(menu_id) = menu_id {
                                let menu_entity = cx.entity();
                                let workspace_dismiss = workspace.clone();
                                cx.subscribe_in(&menu_entity, window, move |_, _, _: &DismissEvent, window, cx| {
                                    let _ = workspace_dismiss
                                        .update(cx, |this, cx| this.close_chat_tab_menu(menu_id, window, cx));
                                })
                                .detach();
                            }
                            let (rename, close, others, right, reopen) =
                                (workspace.clone(), workspace.clone(), workspace.clone(), workspace.clone(), workspace.clone());
                            let edit_tab = edit_tab.clone();
                            menu.when(editable, |menu| {
                                menu.item(crate::style::menu_item(edit_label).on_click(move |_, window, cx| {
                                    rename.update(cx, |this, cx| edit_tab(this, window, cx)).ok();
                                }))
                                .separator()
                            })
                            .item(crate::style::menu_item(t("Close Tab")).on_click(move |_, window, cx| {
                                close
                                    .update(cx, |this, cx| {
                                        this.agent_panel.update(cx, |panel, cx| panel.close_tab(Some(ix), window, cx))
                                    })
                                    .ok();
                            }))
                            .item(crate::style::menu_item(t("Close Other Tabs")).disabled(count < 2).on_click(move |_, window, cx| {
                                others
                                    .update(cx, |this, cx| {
                                        this.agent_panel.update(cx, |panel, cx| panel.close_other_tabs(ix, window, cx))
                                    })
                                    .ok();
                            }))
                            .item(crate::style::menu_item(t("Close Tabs to the Right")).disabled(ix + 1 >= count).on_click(move |_, window, cx| {
                                right
                                    .update(cx, |this, cx| {
                                        this.agent_panel.update(cx, |panel, cx| panel.close_tabs_to_right(ix, window, cx))
                                    })
                                    .ok();
                            }))
                            .separator()
                            .item(crate::style::menu_item(t("Reopen Closed Tab")).on_click(move |_, window, cx| {
                                reopen
                                    .update(cx, |this, cx| this.agent_panel.update(cx, |panel, cx| panel.reopen_tab(window, cx)))
                                    .ok();
                            }))
                        }
                    })
            })),
            )
            .child(
                div().h_full().flex_none().flex().items_center().pl_1()
                    .child(
                        chrome_button("new-chat-tab")
                            .text_color(theme.muted_foreground)
                            .child(Icon::new(IconName::Plus).size(TAB_ACTION_ICON))
                            .on_click(cx.listener(|this, _, window, cx| this.new_tab(&NewTab, window, cx)))
                            .app_tooltip(t("New Tab (⌘T)")),
                    ),
            )
            // The strip past the tabs drags the window.
            .child(Self::drag_region("chat-tabs-drag"))
    }

    pub(super) fn open_chat_tab_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        self.chat_tab_menu_id = self.chat_tab_menu_id.wrapping_add(1);
        self.chat_tab_menu_open = true;
        self.sync_surface_overlay(window, cx);
        self.chat_tab_menu_id
    }

    pub(super) fn close_chat_tab_menu(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_tab_menu_id == id {
            self.chat_tab_menu_open = false;
            self.sync_surface_overlay(window, cx);
        }
    }

    pub(super) fn sync_surface_overlay(&self, window: &mut Window, cx: &mut Context<Self>) {
        let expanded = self.surfaces.read(cx).is_expanded();
        let agent_visible = !expanded && !self.is_terminal_mode(cx) && self.mode == Mode::Agent;
        let covered = self.settings_open
            || (!expanded && (self.overview_open || self.chat_tab_menu_open))
            || (agent_visible && self.agent_panel.read(cx).has_webview_overlay(cx));
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.set_overlay_covered(covered, window, cx));
    }

    pub(super) fn set_overview_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.overview_open = open;
        if !open {
            self.overview_model_picker = false;
            self.overview_access_picker = false;
            self.agent_panel.update(cx, |panel, _| panel.close_overview_picker());
        }
        self.overview_git = None;
        let poll_project = open && !self.active_bot_chat;
        self.overview_poll = poll_project.then(|| cx.spawn(async move |this, cx| {
            loop {
                let Ok((machine, dir)) = this.read_with(cx, |this, _| this.conversation_location()) else {
                    break;
                };
                if let Some(dir) = dir {
                    let target = (machine, dir);
                    let (machine, dir) = target.clone();
                    let snapshot = cx.background_executor()
                        .spawn(async move { git::snapshot(machine.as_deref(), &dir) })
                        .await;
                    if this.update(cx, |this, cx| {
                        let location = this.conversation_location();
                        if location.0 == target.0 && location.1.as_ref() == Some(&target.1) {
                            let result = Some((target, snapshot));
                            if this.overview_git != result {
                                this.overview_git = result;
                                cx.notify();
                            }
                        }
                    }).is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(POLL_INTERVAL).await;
            }
        }));
        cx.notify();
    }

    pub(super) fn render_project_overview(&self, cx: &Context<Self>) -> impl IntoElement {
        let workspace = cx.entity().downgrade();
        let theme = cx.theme();
        Popover::new("project-overview")
            .anchor(Anchor::TopRight)
            .open(self.overview_open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| this.set_overview_open(*open, cx)))
            .p_0()
            .when(self.overview_model_picker, |this| {
                this.border(px(0.5)).border_color(theme.border.opacity(0.55))
            })
            .trigger(
                chrome_button("project-overview-button")
                    .child(Icon::new(IconName::SquareMenu).size(ICON))
                    .text_color(if self.overview_open { theme.primary } else { theme.muted_foreground })
                    .accessibility_label(t("Project Overview")),
            )
            .content(move |_, _, cx| {
                workspace
                    .read_with(cx, |this, cx| {
                        if this.overview_model_picker {
                            this.agent_panel.read(cx).picker().into_any_element()
                        } else if this.overview_access_picker {
                            this.bot_access_picker_content(workspace.clone(), cx)
                        } else {
                            this.project_overview_content(workspace.clone(), cx)
                        }
                    })
                    .unwrap_or_else(|_| div().into_any_element())
            })
    }

    pub(super) fn overview_workspace_row(
        workspace: WeakEntity<Self>,
        entry: Option<&crate::threads::Workspace>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let leading = match entry {
            Some(ws) => crate::workspace_switcher::avatar(
                ws.icon.as_deref(),
                &ws.title,
                crate::style::size::icon_pixels(cx),
                cx,
            ),
            None => Icon::new(IconName::Layers)
                .size(ICON)
                .flex_none()
                .text_color(theme.muted_foreground)
                .into_any_element(),
        };
        let title = entry.map(|ws| ws.title.clone()).unwrap_or_else(crate::remote::this_name);
        let hover = theme.list_hover;
        div()
            .id("overview-workspace")
            .h(layout::CONTROL)
            .px(layout::SPACE_2)
            .rounded(layout::RADIUS)
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            .min_w_0()
            .child(leading)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(title),
            )
            .child(Icon::new(IconName::ChevronRight).size(ICON).flex_none().text_color(theme.muted_foreground))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .on_click(move |_, window, cx| {
                let _ = workspace.update(cx, |this, cx| {
                    this.set_overview_open(false, cx);
                    let machine = this.agent_panel.read(cx).workspace_machine();
                    this.settings.update(cx, |settings, cx| {
                        settings.reset_device_filters(machine, cx);
                        settings.show_workspaces(cx);
                    });
                    this.open_settings_view(window, cx);
                });
            })
            .into_any_element()
    }

    pub(super) fn bot_overview_row(
        id: &'static str,
        leading: AnyElement,
        label: AnyElement,
        trailing: Option<IconName>,
        cx: &App,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        div()
            .id(id)
            .h(layout::CONTROL)
            .px(layout::SPACE_2)
            .rounded(layout::RADIUS)
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            .min_w_0()
            .child(leading)
            .child(label)
            .when_some(trailing, |this, icon| {
                this.child(Icon::new(icon).size(ICON).flex_none().text_color(theme.muted_foreground))
            })
    }

    pub(super) fn bot_overview_label(text: String) -> AnyElement {
        div().flex_1().min_w_0().truncate().child(text).into_any_element()
    }

    pub(super) fn bot_overview_panel() -> Div {
        div().w(px(320.)).p(layout::SPACE_2).flex().flex_col().gap(layout::SPACE_1).text_size(TEXT)
    }

    pub(super) fn bot_overview_folder_row(
        folder: Option<&Path>,
        can_open: bool,
        workspace: WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let label = folder.map_or_else(|| "workspace".to_string(), crate::threads::project_label);
        Self::bot_overview_row(
            "overview-bot-folder",
            Icon::new(IconName::FolderRoot).size(ICON).flex_none().text_color(theme.muted_foreground).into_any_element(),
            Self::bot_overview_label(label),
            can_open.then_some(IconName::FolderTree),
            cx,
        )
        .when(can_open, |row| {
            row.cursor_pointer().hover(|this| this.bg(theme.list_hover)).on_click(move |_, window, cx| {
                let _ = workspace.update(cx, |this, cx| {
                    this.sync_agent_surface_location(window, cx);
                    this.sync_surfaces(window, cx);
                    if this.surfaces.update(cx, |host, cx| {
                        host.open("files", window, cx) || host.open("terminal", window, cx)
                    }) {
                        this.set_overview_open(false, cx);
                    }
                });
            })
        })
        .into_any_element()
    }

    pub(super) fn bot_overview_content(
        &self,
        bot: crate::bots::Bot,
        workspace: WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        use crate::agent_panel::BotModelState;
        let theme = cx.theme().clone();
        let icon_px = crate::style::size::icon_pixels(cx);
        let ws = self.agent_panel.read(cx).active_bot_workspace();
        let custom_row = |id, leading, label, trailing| Self::bot_overview_row(id, leading, label, trailing, cx);
        let ellipsis = Self::bot_overview_label;

        let bot_workspace = workspace.clone();
        let bot_id_for_edit = bot.id.clone();
        let bot_row = custom_row(
            "overview-bot",
            crate::bots::avatar(&bot.avatar, &bot.id, px(18.), cx).into_any_element(),
            ellipsis(bot.name.clone()),
            Some(IconName::ChevronRight),
        )
        .cursor_pointer()
        .hover(|this| this.bg(theme.list_hover))
        .on_click(move |_, window, cx| {
            let _ = bot_workspace.update(cx, |this, cx| {
                this.set_overview_open(false, cx);
                this.agent_panel
                    .update(cx, |panel, cx| panel.open_bot_dialog(Some(bot_id_for_edit.clone()), window, cx));
            });
        });

        let model_row = match self.agent_panel.read(cx).active_bot_model_state(cx) {
            BotModelState::Detecting => custom_row(
                "overview-bot-model",
                Icon::new(IconName::Bot).size(ICON).flex_none().text_color(theme.muted_foreground).into_any_element(),
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme.muted_foreground)
                    .child(t("Detecting agents…"))
                    .into_any_element(),
                None,
            ),
            BotModelState::Failed => custom_row(
                "overview-bot-model",
                Icon::new(IconName::CircleAlert).size(ICON).flex_none().text_color(theme.danger).into_any_element(),
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme.danger)
                    .child(t("Agents unavailable"))
                    .into_any_element(),
                None,
            ),
            BotModelState::EnableAgents | BotModelState::InstallLocal | BotModelState::NoneInstalled => {
                let text = match self.agent_panel.read(cx).active_bot_model_state(cx) {
                    BotModelState::EnableAgents => t("Enable an agent first"),
                    BotModelState::InstallLocal => t("Install a local agent first"),
                    _ => t("No agent installed"),
                };
                let settings_workspace = workspace.clone();
                custom_row(
                    "overview-bot-model",
                    Icon::new(IconName::Bot).size(ICON).flex_none().text_color(theme.muted_foreground).into_any_element(),
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(theme.muted_foreground)
                        .child(text)
                        .into_any_element(),
                    Some(IconName::ChevronRight),
                )
                .cursor_pointer()
                .hover(|this| this.bg(theme.list_hover))
                .on_click(move |_, window, cx| {
                    let _ = settings_workspace.update(cx, |this, cx| {
                        this.set_overview_open(false, cx);
                        let machine = this.agent_panel.read(cx).workspace_machine();
                        this.settings.update(cx, |settings, cx| settings.show_agents_for(machine, cx));
                        this.open_settings_view(window, cx);
                    });
                })
            }
            BotModelState::Ready { agent, label, effort, running } => {
                let picker_workspace = workspace.clone();
                let label_el = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_2)
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .when_some(effort, |this, effort| {
                        this.child(div().flex_none().text_color(theme.muted_foreground).child(effort))
                    })
                    .into_any_element();
                custom_row(
                    "overview-bot-model",
                    crate::agent_icons::agent_icon(&agent, icon_px, cx),
                    label_el,
                    Some(IconName::ChevronRight),
                )
                .when(running, |this| this.opacity(0.5))
                .when(!running, |this| {
                    this.cursor_pointer()
                        .hover(|this| this.bg(theme.list_hover))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            let _ = picker_workspace.update(cx, |this, cx| {
                                let opened = this
                                    .agent_panel
                                    .update(cx, |panel, cx| panel.open_overview_picker(window, cx));
                                if opened {
                                    this.overview_model_picker = true;
                                    cx.notify();
                                }
                            });
                        })
                })
            }
        };

        let access_value = self
            .agent_panel
            .read(cx)
            .active_bot_access()
            .unwrap_or_else(|| bot.access.clone());
        let access_icon = Self::access_icon(&access_value);
        let access_workspace = workspace.clone();
        let access_row = custom_row(
            "overview-bot-access",
            Icon::new(access_icon)
                .size(ICON)
                .flex_none()
                .text_color(theme.muted_foreground)
                .into_any_element(),
            ellipsis(crate::threads::access_name(&access_value).to_string()),
            Some(IconName::ChevronRight),
        )
        .cursor_pointer()
        .hover(|this| this.bg(theme.list_hover))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = access_workspace.update(cx, |this, cx| {
                this.overview_model_picker = false;
                this.overview_access_picker = true;
                cx.notify();
            });
        });

        let im_workspace = workspace.clone();
        let im_bot_id = bot.id.clone();
        let im_row = custom_row(
            "overview-bot-im",
            Icon::new(IconName::Send)
                .size(ICON)
                .flex_none()
                .text_color(theme.muted_foreground)
                .into_any_element(),
            ellipsis(t("IM Channels").to_string()),
            Some(IconName::ChevronRight),
        )
        .cursor_pointer()
        .hover(|this| this.bg(theme.list_hover))
        .on_click(move |_, window, cx| {
            let _ = im_workspace.update(cx, |this, cx| {
                this.set_overview_open(false, cx);
                this.agent_panel.update(cx, |panel, cx| {
                    panel.open_im_channels_for_bot(im_bot_id.clone(), window, cx);
                });
            });
        });

        Self::bot_overview_panel()
            .child(Self::overview_workspace_row(workspace.clone(), ws.as_ref(), cx))
            .child(bot_row)
            .child(model_row)
            .child(access_row)
            .child(Self::bot_overview_folder_row(bot.folder.as_deref(), true, workspace.clone(), cx))
            .child(im_row)
            .children(self.overview_tasks(workspace, cx))
            .into_any_element()
    }

    pub(super) fn group_overview_content(&self, group: GroupOverview, workspace: WeakEntity<Self>, cx: &App) -> AnyElement {
        let panel = self.agent_panel.read(cx);
        let ws = panel.active_workspace();
        let theme = cx.theme();
        let id = group.thread;
        let edit = workspace.clone();
        let group_row = Self::bot_overview_row(
            "overview-group",
            panel.render_group_avatar(id, px(18.), cx),
            Self::bot_overview_label(group.title),
            group.editable.then_some(IconName::ChevronRight),
            cx,
        )
        .when(group.editable, |row| {
            row.cursor_pointer().hover(|this| this.bg(theme.list_hover)).on_click(move |_, window, cx| {
                let _ = edit.update(cx, |this, cx| {
                    this.set_overview_open(false, cx);
                    this.agent_panel.update(cx, |panel, cx| panel.open_group_dialog(Some(id), window, cx));
                });
            })
        });

        let count_key = if !group.member_names.is_empty() && group.member_count > group.member_names.len() {
            "and others ({n} members)"
        } else if group.member_count == 1 {
            "{n} member"
        } else {
            "{n} members"
        };
        let member_count = tf(count_key, &[("n", group.member_count.to_string())]);
        let members = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(layout::SPACE_1)
            .when(!group.member_names.is_empty(), |row| {
                row.child(div().min_w_0().truncate().child(group.member_names.join(t(", "))))
            })
            .child(div().flex_none().text_color(theme.muted_foreground).child(member_count));
        let icon = |name| Icon::new(name).size(ICON).flex_none().text_color(theme.muted_foreground).into_any_element();
        let (access_icon, access_label) = group.shared_access.as_deref().map_or(
            (IconName::Shield, t("Permissions by member")),
            |access| (Self::access_icon(access), crate::threads::access_name(access)),
        );
        let can_open_folder = self.remote.as_ref().map_or(self.work_dir.is_some(), |(_, folder)| folder.is_some());

        Self::bot_overview_panel()
            .child(Self::overview_workspace_row(workspace.clone(), ws.as_deref(), cx))
            .child(group_row)
            .child(Self::bot_overview_row("overview-group-members", icon(IconName::Users), members.into_any_element(), None, cx))
            .child(Self::bot_overview_row("overview-group-access", icon(access_icon), Self::bot_overview_label(access_label.into()), None, cx))
            .child(Self::bot_overview_folder_row(group.folder.as_deref(), can_open_folder, workspace.clone(), cx))
            .child({
                let im_group_ws = workspace.clone();
                Self::bot_overview_row(
                    "overview-group-im",
                    icon(IconName::Send),
                    Self::bot_overview_label(t("IM Channels").to_string()),
                    Some(IconName::ChevronRight),
                    cx,
                )
                .cursor_pointer()
                .hover(|this| this.bg(theme.list_hover))
                .on_click(move |_, window, cx| {
                    let _ = im_group_ws.update(cx, |this, cx| {
                        this.set_overview_open(false, cx);
                        this.agent_panel.update(cx, |panel, cx| {
                            panel.open_im_channels_for_group(id, window, cx);
                        });
                    });
                })
            })
            .children(self.overview_tasks(workspace, cx))
            .into_any_element()
    }

    pub(super) fn access_icon(access: &str) -> IconName {
        match access {
            "edit" => IconName::FilePen,
            "ask" => IconName::ShieldQuestionMark,
            "read_only" => IconName::Lock,
            _ => IconName::LockOpen,
        }
    }

    pub(super) fn bot_access_picker_content(&self, workspace: WeakEntity<Self>, cx: &App) -> AnyElement {
        let theme = cx.theme().clone();
        let current = self
            .agent_panel
            .read(cx)
            .active_bot_access()
            .or_else(|| self.agent_panel.read(cx).active_bot().map(|b| b.access))
            .unwrap_or_else(|| "full".into());
        let back_workspace = workspace.clone();
        let header = div()
            .id("overview-access-back")
            .h(layout::CONTROL)
            .px(layout::SPACE_2)
            .rounded(layout::RADIUS)
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            .cursor_pointer()
            .hover(|this| this.bg(theme.list_hover))
            .child(Icon::new(IconName::ChevronLeft).size(ICON).flex_none().text_color(theme.muted_foreground))
            .child(div().flex_1().font_weight(FontWeight::MEDIUM).child(t("Permissions")))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = back_workspace.update(cx, |this, cx| {
                    this.overview_access_picker = false;
                    cx.notify();
                });
            });

        div()
            .w(px(320.))
            .p(layout::SPACE_2)
            .flex()
            .flex_col()
            .gap(layout::SPACE_1)
            .text_size(TEXT)
            .child(header)
            .children(crate::threads::ACCESS_LEVELS.into_iter().map(|(id, name)| {
                let selected = current == id;
                let ws = workspace.clone();
                div()
                    .id(SharedString::from(format!("overview-access-{id}")))
                    .h(layout::CONTROL)
                    .px(layout::SPACE_2)
                    .rounded(layout::RADIUS)
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_2)
                    .cursor_pointer()
                    .hover(|this| this.bg(theme.list_hover))
                    .child(Icon::new(Self::access_icon(id)).size(ICON).flex_none().text_color(theme.muted_foreground))
                    .child(div().flex_1().child(t(name)))
                    .when(selected, |this| {
                        this.child(Icon::new(IconName::Check).size(ICON).flex_none().text_color(theme.primary))
                    })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = ws.update(cx, |this, cx| {
                            this.agent_panel.update(cx, |panel, cx| panel.set_access(id, cx));
                            this.overview_access_picker = false;
                            this.set_overview_open(false, cx);
                        });
                    })
            }))
            .into_any_element()
    }

    pub(super) fn project_overview_content(&self, workspace: WeakEntity<Self>, cx: &App) -> AnyElement {
        if let Some(bot) = self.agent_panel.read(cx).active_bot() {
            return self.bot_overview_content(bot, workspace, cx);
        }
        if let Some(group) = self.agent_panel.read(cx).active_group_overview() {
            return self.group_overview_content(group, workspace, cx);
        }
        let theme = cx.theme();
        let (machine, dir) = self.conversation_location();
        let ws = self.agent_panel.read(cx).active_workspace();
        let snapshot = self.overview_git.as_ref()
            .filter(|((id, path), _)| id == &machine && Some(path) == dir.as_ref());
        let project = self.agent_panel.read(cx).conversation_project();
        let project_name = project.as_deref().map(crate::threads::project_label)
            .unwrap_or_else(|| t("No project").into());
        let checkout = match (&dir, &project) {
            (Some(dir), Some(project)) if dir != project => t("Worktree"),
            (_, Some(_)) => t("Current folder"),
            _ => t("No project"),
        };
        let git = snapshot.and_then(|(_, git)| git.as_ref());
        let branch = match git {
            Some(git) => git.branch.as_deref().filter(|branch| *branch != "HEAD")
                .unwrap_or_else(|| t("Detached HEAD")),
            None if dir.is_some() && snapshot.is_none() => t("Loading…"),
            None => t("Terminal"),
        };
        let diff = git.map(|git| format!("{} ({})", t("Diff"), git.statuses.len()))
            .unwrap_or_else(|| t("Diff").into());
        let row = |id, icon, label: String, trailing| {
            div().id(id).h(layout::CONTROL).px(layout::SPACE_2).rounded(layout::RADIUS)
                .flex().items_center().gap(layout::SPACE_2).min_w_0()
                .child(Icon::new(icon).size(ICON).flex_none().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
                .child(Icon::new(trailing).size(ICON).flex_none().text_color(theme.muted_foreground))
                .cursor_pointer().hover(|this| this.bg(theme.list_hover))
        };
        let open_surface = |surface| {
            let workspace = workspace.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = workspace.update(cx, |this, cx| {
                    this.sync_agent_surface_location(window, cx);
                    if this.surfaces.update(cx, |host, cx| host.open(surface, window, cx)) {
                        this.set_overview_open(false, cx);
                    }
                });
            }
        };
        let project_workspace = workspace.clone();
        div().w(px(320.)).p(layout::SPACE_2).flex().flex_col().gap(layout::SPACE_1).text_size(TEXT)
            .child(Self::overview_workspace_row(workspace.clone(), ws.as_deref(), cx))
            .when_some(project, |this, project| this.child(
                row("overview-project", IconName::Folder, project_name, IconName::ExternalLink)
                    .aria_label(t("Open in Editor"))
                    .on_click(move |_, window, cx| {
                        let _ = project_workspace.update(cx, |this, cx| {
                            this.set_overview_open(false, cx);
                            this.open_editor_window(machine.clone(), Some(project.clone()), window, cx);
                        });
                    }),
            ))
            .when(dir.is_some(), |this| this.child(
                row("overview-worktree", IconName::GitFork, checkout.into(), IconName::FolderTree)
                    .on_click(open_surface("files")),
            ))
            .child(
                row("overview-branch", IconName::GitBranch, branch.into(), IconName::SquareTerminal)
                    .on_click(open_surface("terminal")),
            )
            .when(git.is_some(), |this| this.child(
                row("overview-diff", IconName::FileDiff, diff, IconName::ChevronRight)
                    .on_click(open_surface("diff")),
            ))
            .children(self.overview_context(cx))
            .children(self.overview_tasks(workspace, cx))
            .into_any_element()
    }

    /// How much context the open thread sends its agent with each message;
    /// amber once the window is nearly full.
    pub(super) fn overview_context(&self, cx: &App) -> Option<AnyElement> {
        use crate::threads::format_tokens;
        let theme = cx.theme();
        let context = self.agent_panel.read(cx).thread_context()?;
        let used = format_tokens(context.tokens);
        let (label, nearly_full) = match context.window.filter(|w| *w > 0) {
            Some(window) => (
                tf("Context {used} / {window}", &[("used", used), ("window", format_tokens(window))]),
                context.tokens.saturating_mul(10) >= window.saturating_mul(8),
            ),
            None => (tf("Context {used}", &[("used", used)]), false),
        };
        Some(
            div().h(layout::CONTROL).px(layout::SPACE_2)
                .flex().items_center().gap(layout::SPACE_2).min_w_0()
                .child(Icon::new(IconName::ChartPie).size(ICON).flex_none().text_color(theme.muted_foreground))
                .child(
                    div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
                        .when(nearly_full, |this| this.text_color(theme.warning))
                        .child(label),
                )
                .into_any_element(),
        )
    }

    /// The open thread's scheduled tasks: the ones that continue it, and
    /// the one that started it. Nothing when it has none.
    pub(super) fn overview_tasks(&self, workspace: WeakEntity<Self>, cx: &App) -> Option<AnyElement> {
        use crate::tasks::RunStatus;
        let theme = cx.theme();
        let (thread_id, tasks) = self.agent_panel.read(cx).thread_tasks()?;
        if tasks.is_empty() {
            return None;
        }
        let thread_machine = self.agent_panel.read(cx).thread_machine(thread_id);
        let thread = Some(thread_id);
        let now = chrono::Local::now().timestamp();
        // Open Settings on its tasks, then do `then` there.
        type SettingsTaskAction = std::rc::Rc<
            dyn Fn(&mut crate::settings::Settings, &mut Window, &mut Context<crate::settings::Settings>),
        >;
        let in_settings = |then: SettingsTaskAction| {
            let workspace = workspace.clone();
            let thread_machine = thread_machine.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = workspace.update(cx, |this, cx| {
                    this.set_overview_open(false, cx);
                    this.settings.update(cx, |settings, cx| {
                        settings.show_tasks_for(thread_machine.clone(), cx);
                        then(settings, window, cx);
                    });
                    this.open_settings_view(window, cx);
                });
            }
        };
        let action = |id: &'static str, icon: IconName, label: &'static str| {
            div().id(id).size(layout::CONTROL).flex_none().rounded(layout::RADIUS)
                .flex().items_center().justify_center()
                .text_color(theme.muted_foreground)
                .cursor_pointer().hover(|this| this.bg(theme.list_hover))
                .aria_label(t(label))
                .child(Icon::new(icon).size(ICON))
        };
        let header = div().mt(layout::SPACE_1).pt(layout::SPACE_1).border_t_1().border_color(theme.border)
            .pl(layout::SPACE_2).flex().items_center().gap(layout::SPACE_1)
            .child(div().flex_1().min_w_0().text_color(theme.muted_foreground).child(t("Scheduled tasks")))
            .child(
                action("overview-tasks-new", IconName::Plus, "New task")
                    .on_click(in_settings(std::rc::Rc::new(move |settings, window, cx| settings.new_task(thread, window, cx)))),
            )
            .child(
                action("overview-tasks-all", IconName::SlidersHorizontal, "All scheduled tasks")
                    .on_click(in_settings(std::rc::Rc::new(|_, _, _| {}))),
            );
        let rows = tasks.into_iter().enumerate().map(|(ix, task)| {
            let dot = match task.last_status {
                RunStatus::Succeeded => Some(theme.success),
                RunStatus::Failed => Some(theme.danger),
                RunStatus::Missed => Some(theme.warning),
                RunStatus::Running => Some(theme.primary),
                RunStatus::Never => None,
            };
            let running = task.last_status == RunStatus::Running;
            let edit = {
                let id = task.id.clone();
                in_settings(std::rc::Rc::new(move |settings, window, cx| settings.edit_task(&id, window, cx)))
            };
            let run = {
                let panel = self.agent_panel.downgrade();
                let id = task.id.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    let _ = panel.update(cx, |panel, cx| panel.run_task_now(&id, cx));
                }
            };
            let toggle = {
                let panel = self.agent_panel.downgrade();
                let id = task.id.clone();
                move |on: &bool, _: &mut Window, cx: &mut App| {
                    let _ = panel.update(cx, |panel, cx| panel.set_task_enabled(&id, *on, cx));
                }
            };
            div().h(px(44.)).pl(layout::SPACE_2).flex().items_center().gap(layout::SPACE_2).min_w_0()
                .child(
                    div().relative().flex_none()
                        .child(Icon::new(IconName::CalendarClock).size(ICON).text_color(theme.muted_foreground))
                        .when_some(dot, |this, color| this.child(
                            div().absolute().top(px(-2.)).right(px(-2.)).size(px(6.)).rounded_full().bg(color),
                        )),
                )
                .child(
                    div().id(("overview-task", ix)).flex_1().min_w_0().flex().flex_col().cursor_pointer()
                        .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(task.title.clone()))
                        .child(
                            div().text_color(theme.muted_foreground).overflow_hidden().text_ellipsis().whitespace_nowrap()
                                .child(task.summary(now)),
                        )
                        .on_click(edit),
                )
                .child(
                    div().id(("overview-task-run", ix)).size(layout::CONTROL).flex_none().rounded(layout::RADIUS)
                        .flex().items_center().justify_center()
                        .text_color(theme.muted_foreground)
                        .aria_label(t("Run now"))
                        .child(Icon::new(if running { IconName::LoaderCircle } else { IconName::Play }).size(ICON))
                        .when(!running, |this| this.cursor_pointer().hover(|this| this.bg(theme.list_hover)).on_click(run)),
                )
                .child(
                    gpui_kit::component::switch::Switch::new(("overview-task-enabled", ix))
                        .checked(task.enabled)
                        .on_click(toggle),
                )
        });
        Some(div().flex().flex_col().child(header).children(rows).into_any_element())
    }

    pub(super) fn render_header(&mut self, reserve_window_buttons: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let terminal_mode = self.is_terminal_mode(cx);
        let window_button_inset = if reserve_window_buttons { px(TRAFFIC_LIGHTS_WIDTH) } else { layout::SPACE_2 };
        let project: SharedString = self
            .root
            .as_ref()
            .map(|p| crate::threads::project_label(p))
            .unwrap_or_else(|| t("No project").into())
            .into();
        let current: Option<String> = match self.mode {
            // The agent window shows its tabs instead.
            Mode::Agent => None,
            Mode::Editor => self
                .active_tab
                .and_then(|ix| self.tabs.get(ix))
                .map(|tab| self.relative_path(&tab.path)),
        };

        div()
            .h(layout::HEADER)
            .pt(layout::HEADER_TOP_INSET)
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .pr_2()
            .when(self.mode == Mode::Agent, |this| this.bg(theme.tab_bar))
            .when(self.mode == Mode::Agent, |this| {
                let can_back = self.agent_panel.read(cx).can_navigate(false);
                let can_forward = self.agent_panel.read(cx).can_navigate(true);
                let shown = self.show_sidebar;
                // Left of the tabs, as in Termany: past the window buttons
                // when the sidebar is hidden.
                this.pl(if shown { layout::SPACE_2 } else { window_button_inset })
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .child(
                                chrome_button("toggle-sidebar")
                                    .child(crate::icons::sidebar().size(ICON))
                                    .text_color(theme.muted_foreground)
                                    .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(&ToggleSidebar, window, cx)))
                                    .app_tooltip(if shown { t("Hide Sidebar (⌘B)") } else { t("Show Sidebar (⌘B)") }),
                            )
                            .when(!terminal_mode, |this| {
                                this.child(
                                    chrome_button("conversation-back")
                                        .disabled(!can_back)
                                        .child(Icon::new(IconName::ChevronLeft).size(ICON))
                                        .text_color(theme.muted_foreground)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.agent_panel.update(cx, |panel, cx| panel.navigate(false, window, cx));
                                        }))
                                        .app_tooltip(t("Previous conversation")),
                                )
                                .child(
                                    chrome_button("conversation-forward")
                                        .disabled(!can_forward)
                                        .child(Icon::new(IconName::ChevronRight).size(ICON))
                                        .text_color(theme.muted_foreground)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.agent_panel.update(cx, |panel, cx| panel.navigate(true, window, cx));
                                        }))
                                        .app_tooltip(t("Next conversation")),
                                )
                            }),
                    )
            })
            .when(self.mode == Mode::Editor, |this| this.map(|this| {
                if self.show_sidebar {
                    this.pl_4()
                } else {
                    this.pl(window_button_inset).child(
                        chrome_button("show-sidebar")
                            .child(crate::icons::sidebar().size(ICON))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_sidebar(&ToggleSidebar, window, cx)
                            }))
                            .app_tooltip(t("Show Sidebar (⌘B)")),
                    )
                }
            }))
            // The agent window's tabs say enough; the editor names its project.
            .when(self.mode == Mode::Editor, |this| this.child(
                div()
                    .id("breadcrumb-project")
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme.foreground))
                    .child(Icon::new(IconName::Folder).size(ICON))
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(project))
                    .on_click(cx.listener(|this, _, window, cx| this.open_folder(&OpenFolder, window, cx))),
            ))
            .when_some(current, |this, current| {
                this.child(div().text_size(TEXT).text_color(theme.muted_foreground).child("/"))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(TEXT)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(current),
                    )
            })
            .when(self.mode == Mode::Agent && terminal_mode, |this| {
                this.child(self.terminal_workspace.update(cx, |tw, cx| tw.render_header_tabs(cx)))
            })
            .when(self.mode == Mode::Agent && !terminal_mode, |this| this.child(self.render_chat_tabs(cx)))
            .when(self.mode == Mode::Editor, |this| {
                this.child(Self::drag_region("header-drag"))
                    .child(
                        chrome_button("back-to-codey")
                            .app_icon(IconName::Code)
                            .on_click(cx.listener(|this, _, window, cx| this.open_editor(&OpenEditor, window, cx)))
                            .app_tooltip(t("Return to Codey")),
                    )
            })
            .when(!self.show_sidebar && self.mode == Mode::Agent && !terminal_mode, |this| {
                this.child(self.render_editor_button("header-editor", cx))
            })
            .when(self.mode == Mode::Agent && !terminal_mode, |this| {
                this.child(div().flex_none().child(self.render_project_overview(cx)))
            })
            .when(!self.surfaces.read(cx).is_visible(), |this| {
                this.child(
                    chrome_button("toggle-surfaces")
                        .app_icon(IconName::PanelRight)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.is_terminal_mode(cx) {
                                this.sync_surfaces(window, cx);
                                this.surfaces.update(cx, |surfaces, cx| surfaces.set_visible(true, window, cx));
                                return;
                            }
                            this.sync_agent_surface_location(window, cx);
                            if this.active_bot_chat && !this.surfaces.read(cx).has_open_allowed() {
                                this.surfaces.update(cx, |surfaces, cx| {
                                    if !surfaces.open("terminal", window, cx) {
                                        surfaces.set_visible(true, window, cx);
                                    }
                                });
                            } else {
                                this.surfaces.update(cx, |surfaces, cx| surfaces.set_visible(true, window, cx));
                            }
                        }))
                        .app_tooltip(t("Surfaces (⌥⌘T)")),
                )
            })
    }

    pub(super) fn sidebar_min_width(&self, cx: &App) -> Pixels {
        if self.mode == Mode::Agent && self.agent_panel.read(cx).sidebar_layout() == SidebarLayout::Left {
            SIDEBAR_MIN + LEFT_RAIL_WIDTH
        } else {
            SIDEBAR_MIN
        }
    }

    /// Reserve the conversation's minimum width before applying the sidebar
    /// preferences. Temporarily narrower panels regain their width as room returns.
    pub(super) fn side_widths(&self, width: Pixels, surfaces_visible: bool, sidebar_min: Pixels) -> (Pixels, Pixels) {
        let surfaces_min = if surfaces_visible { SURFACES_MIN } else { px(0.) };
        let sidebar = if self.show_sidebar {
            self.sidebar_width
                .max(sidebar_min)
                .min((width - CONVERSATION_MIN - surfaces_min).max(px(0.)))
        } else {
            px(0.)
        };
        let surfaces = if surfaces_visible {
            self.surfaces_width.min((width - sidebar - CONVERSATION_MIN).max(px(0.)))
        } else {
            px(0.)
        };
        (sidebar, surfaces)
    }

    pub(super) fn resize_panel_at(
        &mut self,
        divider: PanelDivider,
        width: Pixels,
        pointer: Pixels,
        cx: &mut Context<Self>,
    ) {
        let sidebar_min = self.sidebar_min_width(cx);
        let (sidebar, surfaces) = self.side_widths(width, self.surfaces.read(cx).is_visible(), sidebar_min);
        let (preferred, next) = match divider {
            PanelDivider::Sidebar => {
                let max = (width - surfaces - CONVERSATION_MIN).clamp(sidebar_min, SIDEBAR_MAX);
                (&mut self.sidebar_width, pointer.clamp(sidebar_min, max))
            }
            PanelDivider::Surfaces => {
                let max = (width - sidebar - CONVERSATION_MIN).clamp(SURFACES_MIN, SURFACES_MAX);
                (&mut self.surfaces_width, (width - pointer).clamp(SURFACES_MIN, max))
            }
        };
        if *preferred != next {
            *preferred = next;
            cx.notify();
        }
    }

    pub(super) fn panel_divider(divider: PanelDivider, cx: &Context<Self>) -> impl IntoElement {
        let (id, edge) = match divider {
            PanelDivider::Sidebar => ("sidebar-divider", HandleEdge::Trailing),
            PanelDivider::Surfaces => ("surfaces-divider", HandleEdge::Leading),
        };
        let workspace = cx.entity().downgrade();
        let handle = resize_handle(id, Axis::Horizontal)
            .inside(edge)
            .on_drag(divider, move |divider, _, window, cx| {
                // GPUI starts the drag after the pointer has already moved.
                let inset = window_paddings(window);
                let width = window.viewport_size().width - inset.left - inset.right;
                let pointer = window.mouse_position().x - inset.left;
                let _ = workspace.update(cx, |this, cx| this.resize_panel_at(*divider, width, pointer, cx));
                cx.new(|_| *divider)
            });
        match divider {
            // Keep the sidebar edge seamless at rest while retaining drag-to-resize.
            PanelDivider::Sidebar => handle.with_appearance(std::rc::Rc::new(|ctx, _, cx| {
                use gpui_kit::base::ResizeHandleState;
                let (length, opacity) = match ctx.state() {
                    ResizeHandleState::Idle => (px(0.), 0.),
                    ResizeHandleState::Hovered => (px(20.), 0.35),
                    ResizeHandleState::Pressed => (px(28.), 0.6),
                    ResizeHandleState::Dragging => (px(44.), 0.9),
                };
                Some(
                    div()
                        .flex_none()
                        .flex()
                        .w(px(1.))
                        .h_full()
                        .items_center()
                        .when(length > px(0.), |line| {
                            line.child(deferred(
                                div()
                                    .flex_none()
                                    .rounded(cx.theme().radius_full())
                                    .bg(cx.theme().muted_foreground)
                                    .opacity(opacity)
                                    .w(px(3.))
                                    .h(length)
                                    .ml(px(-1.)),
                            ))
                        })
                        .into_any_element(),
                )
            })),
            PanelDivider::Surfaces => handle,
        }
    }
}
