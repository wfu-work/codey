//! Bots section in the agent sidebar: workspace bot list, badges, rows, and menus.

use super::*;

impl AgentPanel {
    // ---- Sidebar ------------------------------------------------------------

    /// The bots of the workspace shown.
    pub(crate) fn workspace_bots(&self) -> Vec<Bot> {
        let s = self.s();
        s.store
            .bots
            .iter()
            .filter(|b| self.workspace.is_some() && s.store.bot_workspace(b).map(|w| &w.id) == self.workspace.as_ref())
            .cloned()
            .collect()
    }

    /// Bots offered in the new-conversation target picker, in the same
    /// most-recently-active order as the sidebar.
    pub(crate) fn picker_bots(&self) -> Vec<crate::project_picker::BotOption> {
        if !self.workspace_has_bots() {
            return Vec::new();
        }
        self.bot_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                BotEntry::Bot(bot, _, _, _) => Some(crate::project_picker::BotOption {
                    id: bot.id,
                    name: bot.name,
                    avatar: bot.avatar,
                }),
                BotEntry::Group(..) => None,
            })
            .collect()
    }

    /// Whether the workspace shown supports bots and Bots are enabled in Settings.
    pub(crate) fn workspace_has_bots(&self) -> bool {
        let s = self.s();
        if !s.store.sidebar_tabs.bots {
            return false;
        }
        let Some(ws) = s.store.workspaces.iter().find(|w| Some(&w.id) == self.workspace.as_ref()) else {
            return false;
        };
        match ws.device.as_deref() {
            None => true,
            Some(machine) => {
                !ws.id.starts_with(crate::threads::LEGACY_WORKSPACE)
                    && (!crate::ssh::is_ssh(machine) || crate::ssh::keeps_own(machine))
                    && crate::desktop_core::client::supports_bots(machine)
            }
        }
    }

    /// `(running, unread)` state for the Bots tab badge in the active workspace.
    pub(crate) fn bots_tab_badge(&self) -> (bool, bool) {
        if !self.workspace_has_bots() {
            return (false, false);
        }
        let bots = self.workspace_bots();
        let s = self.s();
        let mut running = false;
        let mut unread = false;
        for bot in &bots {
            if let Some(chat) = s.store.threads.iter().find(|t| {
                t.machine == bot.device
                    && t.is_bot_chat()
                    && t.group.is_some()
                    && t.bot.as_deref() == Some(&bot.id)
            }) {
                running |= !s.group_busy(chat.id).is_empty();
                unread |= s.unread.contains(&chat.id);
            }
        }
        if cfg!(feature = "bot-groups") {
            for thread in s.store.threads.iter().filter(|t| t.is_group_chat() && !t.settled && self.in_active_workspace(t)) {
                running |= !s.group_busy(thread.id).is_empty();
                unread |= s.unread.contains(&thread.id);
            }
        }
        (running, unread)
    }

    fn bot_entries(&self) -> Vec<BotEntry> {
        let bots = self.workspace_bots();
        let s = self.s();
        let mut entries = Vec::new();
        for bot in &bots {
            let chat = s.store.threads.iter().find(|t| {
                t.machine == bot.device
                    && t.is_bot_chat()
                    && t.group.is_some()
                    && t.bot.as_deref() == Some(&bot.id)
            });
            let preview = chat
                .and_then(|t| t.group.as_ref())
                .and_then(|g| last_chat_preview(g, &[], false))
                .or_else(|| {
                    let desc = markdown_preview_text(&bot.description);
                    (!desc.is_empty()).then_some(desc)
                });
            let updated = chat.map_or(bot.created_at, |t| t.updated_at.max(bot.created_at));
            entries.push(BotEntry::Bot(Box::new(bot.clone()), chat.map(|t| t.id), preview, updated));
        }
        if cfg!(feature = "bot-groups") {
            for thread in s.store.threads.iter().filter(|t| t.is_group_chat() && !t.settled && self.in_active_workspace(t)) {
                let group = thread.group.as_ref().expect("a group");
                let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
                let preview = last_chat_preview(group, &members, true);
                entries.push(BotEntry::Group(thread.id, thread.title.clone(), members, preview, thread.updated_at));
            }
        }
        // Like a messenger: the latest conversation first.
        entries.sort_by_key(|e| {
            let (updated, key) = match e {
                BotEntry::Bot(bot, _, _, updated) => (*updated, bot.id.clone()),
                BotEntry::Group(id, _, _, _, updated) => (*updated, id.to_string()),
            };
            (std::cmp::Reverse(updated), key)
        });
        entries
    }

    /// The Bots section of the sidebar (standalone tab or collapsible section in unified List layout).
    pub(crate) fn render_bots_section(
        &self,
        list: Stateful<Div>,
        collapsible: bool,
        collapsed: bool,
        top_gap: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if !self.workspace_has_bots() {
            return list;
        }
        let theme = cx.theme().clone();
        let icon_button = |id: &'static str, icon: IconName| {
            crate::style::chrome_button(id).child(Icon::new(icon).size(ICON)).text_color(theme.muted_foreground)
        };
        let header = div()
            .id("bots-section-row")
            .flex_none()
            .when(top_gap, |d| d.mt(layout::SPACE_3))
            .h(layout::SIDEBAR_NAV_ROW)
            .flex()
            .items_center()
            .px(layout::SIDEBAR_ROW_INSET)
            .child(
                div()
                    .id("bots-section")
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_1)
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .when(collapsible, |d| {
                        d.cursor_pointer()
                            .hover(|d| d.text_color(theme.foreground))
                            .child(
                                Icon::new(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(12.)),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.collapsed_sections.insert(super::super::SidebarTab::Bots) {
                                    this.collapsed_sections.remove(&super::super::SidebarTab::Bots);
                                }
                                cx.notify();
                            }))
                    })
                    .child(t("Bots")),
            )
            .child(
                div()
                    .id("bots-section-actions")
                    .flex_none()
                    .flex()
                    .items_center()
                    .when(cfg!(feature = "bot-groups"), |actions| {
                        actions.child(
                            icon_button("new-group-chat", IconName::Users)
                                .accessibility_label(t("New group chat"))
                                .on_click(cx.listener(|this, _, window, cx| this.open_group_dialog(None, window, cx)))
                                .app_tooltip(t("New group chat")),
                        )
                    })
                    .child(
                        icon_button("new-bot", IconName::Plus)
                            .accessibility_label(t("Create bot"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_bot_dialog(None, window, cx)))
                            .app_tooltip(t("Create bot")),
                    ),
            );
        let mut list = list.child(header);
        if collapsed {
            return list;
        }
        let entries = self.bot_entries();
        if entries.is_empty() {
            return list.child(
                div()
                    .id("bots-empty")
                    .px(layout::SIDEBAR_ROW_INSET)
                    .py_1()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(t("No bots yet")),
            );
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        for entry in entries {
            rows.push(self.render_bot_row(entry, cx));
        }
        list = list.child(div().flex_none().flex().flex_col().gap(px(2.)).children(rows));
        list
    }

    fn render_bot_row(&self, entry: BotEntry, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let panel = cx.entity().downgrade();
        let s = self.s();
        // A chat is marked while it, or a thread of its bots' work, is shown.
        let shown = (self.sidebar_tab() != super::super::SidebarTab::Terminal)
            .then(|| self.active.and_then(|id| s.thread(id)).map(|t| t.member_of.unwrap_or(t.id)))
            .flatten();
        let (key, face, title, subtitle, active, busy, unread): (SharedString, AnyElement, String, Option<String>, bool, bool, bool) =
            match &entry {
                BotEntry::Bot(bot, chat, preview, _) => (
                    format!("bot-{}", bot.id).into(),
                    bots::avatar(&bot.avatar, &bot.id, px(36.), cx).into_any_element(),
                    bot.name.clone(),
                    preview.clone(),
                    chat.is_some() && shown == *chat,
                    chat.is_some_and(|c| !self.hub.read(cx).group_busy(c).is_empty()),
                    chat.is_some_and(|c| s.unread.contains(&c)),
                ),
                BotEntry::Group(id, title, members, preview, _) => (
                    format!("group-{id}").into(),
                    stacked_avatars(members.iter(), px(36.), cx),
                    title.clone(),
                    preview.clone(),
                    shown == Some(*id),
                    !self.hub.read(cx).group_busy(*id).is_empty(),
                    s.unread.contains(id),
                ),
            };
        drop(s);
        let menu: PopupMenuBuilder = match &entry {
            BotEntry::Bot(bot, _, _, _) => Box::new(bot_menu(panel.clone(), bot.id.clone())),
            BotEntry::Group(id, _, _, _, _) => Box::new(group_menu(panel.clone(), *id)),
        };
        let menu = std::rc::Rc::new(menu);
        let target = match &entry {
            BotEntry::Bot(bot, _, _, _) => Ok(bot.id.clone()),
            BotEntry::Group(id, _, _, _, _) => Err(*id),
        };
        let open = cx.listener(move |this: &mut Self, _: &ClickEvent, window, cx| match &target {
            Ok(bot) => this.open_bot(bot, window, cx),
            Err(id) => this.select_thread(*id, window, cx),
        });
        let menu_background = theme.sidebar.opacity(1.).blend(if active { theme.list_active } else { theme.list_hover });
        let trigger_menu = menu.clone();
        div()
            .id(key)
            .group("bot-row")
            .flex_none()
            .min_h(px(56.))
            .py(px(9.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(12.))
            .cursor_pointer()
            .when(active, |this| this.bg(theme.list_active))
            .when(!active, |this| this.hover(|this| this.bg(theme.list_hover)))
            .child(face)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(2.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(TEXT)
                            .font_weight(if unread { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                            .text_color(theme.foreground)
                            .child(display_title(&title)),
                    )
                    .when_some(subtitle, |this, preview| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(rems(0.86))
                                .text_color(theme.muted_foreground)
                                .child(preview),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .relative()
                    .min_w(px(24.))
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        div()
                            .group_hover("bot-row", |this| this.invisible())
                            .map(|this| {
                                if busy {
                                    this.child(super::super::render_working(cx))
                                } else if unread {
                                    this.child(div().size(px(8.)).rounded_full().bg(theme.primary))
                                } else {
                                    this
                                }
                            }),
                    )
                    .child(
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .invisible()
                            .group_hover("bot-row", |this| this.visible())
                            .child(
                                crate::style::chrome_button("bot-row-menu")
                                    .custom(
                                        gpui_kit::component::button::ButtonCustomVariant::new(cx)
                                            .color(menu_background)
                                            .hover(menu_background)
                                            .active(menu_background)
                                            .foreground(theme.muted_foreground)
                                            .shadow(false),
                                    )
                                    .child(Icon::new(IconName::Ellipsis).size(ICON))
                                    .text_color(theme.muted_foreground)
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .dropdown_menu(move |menu, window, cx| trigger_menu(menu, window, cx)),
                            ),
                    ),
            )
            .on_click(open)
            .context_menu(move |m, window, cx| menu(m, window, cx))
            .into_any_element()
    }

}

/// A group's face: its first bots' faces, overlapping.
pub(super) fn stacked_avatars<'a>(members: impl Iterator<Item = &'a Bot>, size: Pixels, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let shown: Vec<&Bot> = members.take(3).collect();
    if shown.is_empty() {
        return bots::avatar("👥", "group", size, cx).into_any_element();
    }
    let small = if shown.len() == 1 { size } else { size * 0.72 };
    let step = if shown.len() == 1 { px(0.) } else { (size - small) / (shown.len() - 1) as f32 };
    div()
        .relative()
        .flex_none()
        .size(size)
        .children(shown.iter().enumerate().map(|(n, bot)| {
            div()
                .absolute()
                .left(step * n as f32)
                .top(if n % 2 == 0 { px(0.) } else { size - small })
                .rounded_full()
                .bg(theme.background)
                .border_1()
                .border_color(theme.background)
                .child(bots::avatar(&bot.avatar, &bot.id, small - px(2.), cx))
        }))
        .into_any_element()
}

fn bot_menu(panel: WeakEntity<AgentPanel>, id: String) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let (open, edit, im_panel, delete) = (panel.clone(), panel.clone(), panel.clone(), panel.clone());
        let (a, c, im_id, d) = (id.clone(), id.clone(), id.clone(), id.clone());
        menu.item(crate::style::menu_item_with_icon(t("Open chat"), IconName::MessageCircle).on_click(move |_, window, cx| {
            open.update(cx, |this, cx| this.open_bot(&a, window, cx)).ok();
        }))
        .item(crate::style::menu_item_with_icon(t("Edit bot…"), IconName::Pencil).on_click(move |_, window, cx| {
            edit.update(cx, |this, cx| this.open_bot_dialog(Some(c.clone()), window, cx)).ok();
        }))
        .item(crate::style::menu_item_with_icon(t("IM Channels…"), IconName::Send).on_click(move |_, window, cx| {
            im_panel
                .update(cx, |this, cx| this.open_im_channels_for_bot(im_id.clone(), window, cx))
                .ok();
        }))
        .separator()
        .item(crate::style::menu_item_with_icon(t("Delete…"), IconName::Trash).on_click(move |_, window, cx| {
            delete.update(cx, |this, cx| this.confirm_delete_bot(d.clone(), window, cx)).ok();
        }))
    }
}

fn group_menu(panel: WeakEntity<AgentPanel>, id: u64) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let (edit, im_panel, delete) = (panel.clone(), panel.clone(), panel.clone());
        menu.item(crate::style::menu_item_with_icon(t("Edit group chat…"), IconName::UserPlus).on_click(move |_, window, cx| {
            edit.update(cx, |this, cx| this.open_group_dialog(Some(id), window, cx)).ok();
        }))
        .item(crate::style::menu_item_with_icon(t("IM Channels…"), IconName::Send).on_click(move |_, window, cx| {
            im_panel
                .update(cx, |this, cx| this.open_im_channels_for_group(id, window, cx))
                .ok();
        }))
        .separator()
        .item(crate::style::menu_item_with_icon(t("Delete…"), IconName::Trash).on_click(move |_, window, cx| {
            delete.update(cx, |this, cx| this.confirm_delete(id, window, cx)).ok();
        }))
    }
}
