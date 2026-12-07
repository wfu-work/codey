//! Bot and group chat view: intro header, live working indicator, incoming peer cards,
//! and composer @mention completion menu.

use super::*;

impl AgentPanel {
    // ---- Conversation -------------------------------------------------------

    pub(crate) fn render_group_avatar(&self, id: u64, size: Pixels, cx: &App) -> AnyElement {
        let s = self.s();
        let members = s
            .thread(id)
            .and_then(|thread| thread.group.as_ref())
            .into_iter()
            .flat_map(|chat| &chat.bots)
            .filter_map(|id| s.store.bot(id));
        stacked_avatars(members, size, cx)
    }

    /// A bot or group chat: what was said, who is answering, and the composer.
    pub(crate) fn render_group_chat(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(thread) = self.s().thread(id).cloned() else { return div().into_any_element() };
        let Some(group) = thread.group.as_ref() else { return div().into_any_element() };
        let members: Vec<Bot> = {
            let s = self.s();
            group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect()
        };
        let busy = self.hub.read(cx).group_busy(id);

        // Keep to the newest message or live streaming bubble, unless scrolled up.
        let live_progress: usize = {
            let s = self.s();
            busy.iter()
                .filter_map(|b| s.bot_active_turn(id, b))
                .filter_map(|(member_id, range)| s.thread(member_id)?.items.get(range))
                .map(|slice| {
                    slice.len() * 1024
                        + slice
                            .iter()
                            .map(|item| match item {
                                ChatItem::Assistant(text) => text.len(),
                                ChatItem::Tool { title, .. } => title.len(),
                                _ => 0,
                            })
                            .sum::<usize>()
                })
                .sum()
        };
        let shape = (id, group.messages.len(), busy.len().wrapping_mul(1_000_003).wrapping_add(live_progress));
        if self.group_shown != Some(shape) {
            if self.group_shown.is_none_or(|(shown, _, _)| shown != id) {
                self.group_follow = true;
            }
            self.group_shown = Some(shape);
            if self.group_follow {
                // Applied at the next layout, with the new message in it.
                self.group_scroll.scroll_to_bottom();
            }
        }

        let is_group = thread.is_group_chat();
        let chat_machine = thread.machine.clone();
        let chat_workspace = if chat_machine.is_none() {
            thread.chat_workspace()
        } else {
            thread
                .group
                .as_ref()
                .and_then(|g| g.folder.clone())
                .or_else(|| thread.project.clone())
                .or_else(|| {
                    let device = chat_machine.as_deref()?;
                    let bot_id = thread.bot.as_deref()?;
                    self.resolve_remote_bot_workspace(device, bot_id, cx)
                })
        };
        let private_bot = (!is_group).then(|| members.first()).flatten();
        let (user_bg, user_fg) = user_bubble_palette(private_bot, theme.is_dark());

        let mut messages = div()
            .w_full()
            .max_w(layout::CONTENT_MAX)
            .mx_auto()
            .px(layout::SPACE_6)
            .py(layout::SPACE_6)
            .flex()
            .flex_col();
        if group.messages.is_empty() && is_group {
            let description = self.s().store.group_of(&thread).map(|g| g.description.clone()).unwrap_or_default();
            messages = messages.child(self.render_group_intro(&thread.title, &description, &members, cx));
        }
        let mut previous: Option<&GroupMessage> = None;
        let mut skip_next = false;
        for (ix, message) in group.messages.iter().enumerate() {
            if skip_next {
                skip_next = false;
                continue;
            }
            // Where a private chat's next topic starts, with a fresh context.
            if ix > 0 && group.topics.iter().skip(1).any(|topic| topic.from == ix) {
                messages = messages.child(
                    div()
                        .mt(px(22.))
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_3)
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .child(div().flex_1().h(px(1.)).bg(theme.border))
                        .child(t("New topic"))
                        .child(div().flex_1().h(px(1.)).bg(theme.border)),
                );
                previous = None;
            }
            let follows = previous.is_some_and(|p| p.from == message.from && message.at.saturating_sub(p.at) < 300);
            let gap = if follows { px(8.) } else { px(18.) };
            let element = match &message.from {
                None if message.peer_from.is_some() => {
                    let peer = message.peer_from.as_ref().unwrap();
                    let next_reply = group.messages.get(ix + 1).filter(|next| {
                        next.from.is_some()
                            && next.direct_messages.is_empty()
                            && next.images.is_empty()
                    });
                    if next_reply.is_some() {
                        skip_next = true;
                    }
                    let responder_name = next_reply
                        .and_then(|r| r.from.as_deref())
                        .and_then(|bid| members.iter().find(|b| b.id == bid).map(|b| b.name.as_str()))
                        .or_else(|| members.first().map(|b| b.name.as_str()))
                        .unwrap_or("Bot");
                    Some(self.render_incoming_peer_card(id, ix, peer, message, next_reply, responder_name, cx))
                }
                None if message.text.trim().is_empty() && message.images.is_empty() => None,
                None => Some(self.render_bot_user_message(id, ix, message, user_bg, user_fg, cx)),
                Some(bot) => self.render_bot_message(
                    id,
                    ix,
                    message,
                    members.iter().find(|b| &b.id == bot),
                    is_group && !follows,
                    chat_machine.as_deref(),
                    chat_workspace.as_deref(),
                    cx,
                ),
            };
            let Some(element) = element else { continue };
            messages = messages.child(div().when(ix > 0, |this| this.mt(gap)).child(element));
            previous = Some(message);
        }
        for bot in busy.iter().filter_map(|b| members.iter().find(|m| &m.id == b)) {
            messages = messages.child(self.render_bot_working(
                id,
                bot,
                is_group,
                chat_machine.as_deref(),
                chat_workspace.as_deref(),
                cx,
            ));
        }

        let scroll_to_bottom = (!self.group_follow).then(|| {
            div()
                .absolute()
                .bottom(px(12.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    Button::new("bot-scroll-bottom")
                        .outline()
                        .rounded_full()
                        .w(px(34.))
                        .h(px(34.))
                        .p_0()
                        .bg(theme.background)
                        .shadow_sm()
                        .child(Icon::new(IconName::ArrowDown).size(ICON).text_color(theme.foreground))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.group_follow = true;
                            this.group_scroll.scroll_to_bottom();
                            cx.notify();
                        })),
                )
        });

        div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("group-messages")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.group_scroll)
                            .on_scroll(cx.listener(|this, _, _, cx| {
                                // Reading back stops following; reaching the end resumes it.
                                let offset = this.group_scroll.offset().y;
                                let max = this.group_scroll.max_offset().y;
                                let follow = -offset >= max - px(24.);
                                if follow != this.group_follow {
                                    this.group_follow = follow;
                                    cx.notify();
                                }
                            }))
                            .child(messages),
                    )
                    .children(scroll_to_bottom),
            )
            .child(
                div()
                    .w_full()
                    .max_w(layout::CONTENT_MAX)
                    .mx_auto()
                    .px(layout::SPACE_6)
                    .pb(layout::SPACE_4)
                    .pt(layout::SPACE_2)
                    .flex_none()
                    .child(self.render_composer(Some(&thread), window, cx)),
            )
            .into_any_element()
    }

    fn render_group_intro(&self, title: &str, description: &str, members: &[Bot], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        div()
            .pt(px(48.))
            .pb(px(24.))
            .flex()
            .flex_col()
            .items_center()
            .gap(layout::SPACE_2)
            .child(stacked_avatars(members.iter(), px(48.), cx))
            .child(div().mt(layout::SPACE_2).text_size(rems(1.5)).font_weight(FontWeight::MEDIUM).child(display_title(title)))
            .when(!description.trim().is_empty(), |this| {
                this.child(div().max_w(px(480.)).text_size(TEXT).text_center().child(description.trim().to_string()))
            })
            .child(
                div()
                    .max_w(px(480.))
                    .text_size(TEXT)
                    .text_center()
                    .text_color(theme.muted_foreground)
                    .child(t("Every bot here can answer what you write. Mention one with @ to ask it alone; bots can mention each other to hand work on.")),
            )
            .child(
                div().mt(layout::SPACE_2).flex().flex_wrap().justify_center().gap(layout::SPACE_2).children(members.iter().map(|bot| {
                    div()
                        .px(layout::SPACE_2)
                        .py(px(4.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .rounded_full()
                        .border_1()
                        .border_color(theme.border)
                        .text_size(TEXT)
                        .child(bots::avatar(&bot.avatar, &bot.id, px(18.), cx))
                        .child(bot.name.clone())
                        .when(!bot.description.is_empty(), |this| {
                            this.child(div().max_w(px(180.)).truncate().text_color(theme.muted_foreground).child(bot.description.clone()))
                        })
                })),
            )
            .into_any_element()
    }

    /// Stream the reply as bubbles and show the current step below them.
    fn render_bot_working(
        &self,
        chat_id: u64,
        bot: &Bot,
        is_group: bool,
        machine: Option<&str>,
        workspace: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let panel = cx.entity().downgrade();
        let state = self.s();
        let active = state
            .bot_active_turn(chat_id, &bot.id)
            .and_then(|(member_id, range)| state.thread(member_id).map(|member| (member, range)));

        let mut step_label = t("Working…").to_string();
        let mut live_bubbles: Vec<String> = Vec::new();
        let mut linked_images = Vec::new();
        let mut remote_images: Vec<super::super::AttachmentItem> = Vec::new();
        let mut file_cards = Vec::new();
        let mut approvals: Vec<AnyElement> = Vec::new();
        let mut live_exchanges: Vec<bots::PeerExchange> = Vec::new();
        let remote = machine.is_some();

        if let Some((member, range)) = active {
            if let Some(list) = state.bot_runtime.active_peer_exchanges.get(&member.id) {
                live_exchanges = list.clone();
            }
            if let Some(slice) = member.items.get(range.clone()) {
                for (offset, item) in slice.iter().enumerate() {
                    if matches!(item, ChatItem::Approval { decision: None, .. }) {
                        approvals.push(self.render_item(member.id, range.start + offset, item, false, cx));
                    }
                    for img in super::super::generated_tool_images(item) {
                        super::super::push_unique_file(&mut linked_images, img, remote);
                    }
                    super::super::collect_written_file_from_item(item, workspace, remote, false, &mut file_cards);
                }
                let scope = super::super::TurnGenerationScope::from_slice(slice, None, None, true);
                live_bubbles = turn_bubbles(slice);
                prepare_reply_bubbles(
                    &mut live_bubbles,
                    workspace,
                    remote,
                    scope,
                    &mut linked_images,
                    &mut file_cards,
                );
                if let Some(device) = machine {
                    let refs: Vec<&str> = live_bubbles.iter().map(String::as_str).collect();
                    self.collect_remote_generated_files(
                        device,
                        workspace,
                        &refs,
                        scope,
                        &mut remote_images,
                        &mut file_cards,
                        cx,
                    );
                }
                step_label = live_bot_step_label(slice);
            }
        }
        drop(state);
        let mut live_image_items = self.resolve_attachment_items(&linked_images, machine, cx);
        for item in remote_images {
            if !live_image_items.iter().any(|existing| existing.target == item.target) {
                live_image_items.push(item);
            }
        }

        let avatar = bots::working_avatar(
            &bot.avatar,
            &bot.id,
            if is_group { px(20.) } else { px(24.) },
            SharedString::from(format!("working-avatar-{}", bot.id)),
            cx,
        );
        let step = div()
            .min_w_0()
            .truncate()
            .text_size(TEXT)
            .text_color(theme.muted_foreground)
            .child(ShimmerText::new(step_label).id(SharedString::from(format!("typing-{}", bot.id))));
        let status = div().max_w(relative(0.84)).py(px(2.));
        let (sender, status) = if is_group {
            (Some(bot_sender_identity(avatar, bot.name.clone(), cx)), status.child(step))
        } else {
            (None, status.flex().items_center().gap(px(8.)).child(avatar).child(step))
        };

        div()
            .id(SharedString::from(format!("group-active-{}", bot.id)))
            .mt(px(14.))
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(8.))
            .children(sender)
            .when(!live_exchanges.is_empty(), |this| {
                this.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(6.))
                        .children(
                            live_exchanges
                                .iter()
                                .enumerate()
                                .map(|(ex_ix, ex)| self.render_peer_exchange_card(ex, &format!("live-{}", bot.id), ex_ix, cx)),
                        ),
                )
            })
            .when(!live_bubbles.is_empty(), |this| {
                this.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(6.))
                        .children(live_bubbles.into_iter().enumerate().map(|(seg_ix, segment)| {
                            render_markdown_bubble(
                                SharedString::from(format!("bot-live-{}-{seg_ix}", bot.id)),
                                &segment,
                                false,
                                machine.map(str::to_string),
                                workspace,
                                panel.clone(),
                                cx,
                            )
                        })),
                )
            })
            .when(!live_image_items.is_empty(), |this| {
                this.child(super::super::render_attachment_items(
                    "bot-live-linked-image",
                    0,
                    &live_image_items,
                    false,
                    (360., 260.),
                    machine.map(str::to_string),
                    panel.clone(),
                    &theme,
                ))
            })
            .when(!file_cards.is_empty(), |this| {
                this.child(
                    div().w_full().max_w(relative(0.84)).child(super::super::render_file_cards(
                        "bot-live-file-card",
                        0,
                        &file_cards,
                        machine.map(str::to_string),
                        workspace,
                        panel.clone(),
                        &theme,
                    )),
                )
            })
            .child(status)
            .when(!approvals.is_empty(), |this| {
                this.child(
                    div()
                        .w_full()
                        .max_w(relative(0.84))
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(approvals),
                )
            })
            .into_any_element()
    }

    /// Collapsible DouChat-style card for an *incoming* private message received
    /// in a bot's 1-on-1 chat, symmetrically mirroring [`Self::render_peer_exchange_card`].
    #[allow(clippy::too_many_arguments)]
    fn render_incoming_peer_card(
        &self,
        chat_id: u64,
        ix: usize,
        peer: &bots::PeerSender,
        incoming: &GroupMessage,
        reply: Option<&GroupMessage>,
        responder_name: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let card_key = format!("incoming-{chat_id}-{ix}");
        let collapsed = self.collapsed_peer_cards.contains(&card_key);
        let toggle_key = card_key.clone();
        let from_avatar = peer.avatar.as_deref().unwrap_or("🤖");
        let from_seed = peer.bot_id.as_deref().unwrap_or(peer.name.as_str());
        let sender_chat_id = peer.bot_id.as_deref().and_then(|bid| {
            self.s()
                .store
                .threads
                .iter()
                .find(|t| t.is_bot_chat() && t.bot.as_deref() == Some(bid))
                .map(|t| t.id)
        });

        div()
            .id(SharedString::from(format!("peer-in-card-{chat_id}-{ix}")))
            .w_full()
            .max_w(relative(0.84))
            .min_w_0()
            .p(px(10.))
            .rounded(px(14.))
            .bg(theme.secondary.opacity(0.55))
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .id(SharedString::from(format!("peer-in-toggle-{chat_id}-{ix}")))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .hover(|this| this.text_color(theme.foreground))
                    .child(Icon::new(IconName::Lock).size(px(12.)))
                    .child(tf("Private message from {name}", &[("name", peer.name.clone())]))
                    .child(Icon::new(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown }).size(px(12.)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.collapsed_peer_cards.remove(&toggle_key) {
                            this.collapsed_peer_cards.insert(toggle_key.clone());
                        }
                        cx.notify();
                    })),
            )
            .when(!collapsed, |this| {
                let from_row = div()
                    .id(SharedString::from(format!("peer-in-jump-{chat_id}-{ix}")))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .when(sender_chat_id.is_some(), |el| {
                        el.cursor_pointer().hover(|h| h.text_color(theme.foreground))
                    })
                    .child(t("From"))
                    .child(bots::avatar(from_avatar, from_seed, px(18.), cx))
                    .child(div().font_weight(FontWeight::MEDIUM).text_color(theme.foreground).child(peer.name.clone()))
                    .when_some(sender_chat_id, |el, cid| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            this.select_thread(cid, window, cx);
                        }))
                    });

                let reply_block = match reply {
                    Some(rep) if rep.error => div()
                        .w_full()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(10.))
                        .bg(theme.danger.opacity(0.08))
                        .text_xs()
                        .text_color(theme.danger)
                        .child(tf("↳ {name} failed: {error}", &[("name", responder_name.to_string()), ("error", rep.text.clone())])),
                    Some(rep) => {
                        let clean = bots::strip_bubble_tags(&super::super::without_control_lines_for_bubbles(&rep.text));
                        div()
                            .w_full()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(10.))
                            .bg(theme.secondary.opacity(0.45))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(tf("↳ {name} replied", &[("name", responder_name.to_string())])),
                            )
                            .child(
                                div()
                                    .text_size(TEXT)
                                    .line_height(relative(1.5))
                                    .text_color(theme.foreground)
                                    .child(gpui_kit::base::SelectableText::new(
                                        SharedString::from(format!("peer-in-reply-{chat_id}-{ix}")),
                                        clean,
                                    )),
                            )
                    }
                    None => div()
                        .w_full()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(10.))
                        .bg(theme.secondary.opacity(0.35))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tf("↳ Waiting for {name}…", &[("name", responder_name.to_string())])),
                };

                this.child(
                    div()
                        .w_full()
                        .p(px(10.))
                        .rounded(px(10.))
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border.opacity(0.7))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(from_row)
                        .child(
                            div()
                                .text_size(TEXT)
                                .line_height(relative(1.5))
                                .text_color(theme.foreground)
                                .child(gpui_kit::base::SelectableText::new(
                                    SharedString::from(format!("peer-in-query-{chat_id}-{ix}")),
                                    incoming.text.clone(),
                                )),
                        )
                        .child(reply_block),
                )
            })
            .into_any_element()
    }


    /// Show matching mention targets above the composer without moving the chat.
    pub(crate) fn with_mention_menu(
        &self,
        thread: Option<&Thread>,
        composer: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = thread.filter(|t| t.is_group_chat()).and_then(|t| t.group.as_ref());
        let (Some(group), Some(selected)) = (group, self.mention_selection) else { return composer };
        let input = self.composer.read(cx);
        if !self.composer_focus_handle(cx).is_focused(window)
            || input.selected_range() != (input.cursor()..input.cursor())
        {
            return composer;
        }
        let text = input.value();
        let Some((_, query)) = mention_query(&text, input.cursor()) else { return composer };
        let query = query.to_lowercase();
        let theme = cx.theme().clone();
        let s = self.s();
        let everyone = t("Everyone");
        let mut options = Vec::new();
        if everyone.to_lowercase().contains(&query) || "all".starts_with(&query) || "everyone".starts_with(&query) {
            options.push((
                everyone,
                "all",
                div()
                    .size(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme.secondary)
                    .child(Icon::new(IconName::AtSign).size(px(13.)).text_color(theme.muted_foreground)),
            ));
        }
        for bot in group.bots.iter().filter_map(|id| s.store.bot(id)) {
            if bot.name.to_lowercase().contains(&query) {
                options.push((bot.name.as_str(), bot.name.as_str(), bots::avatar(&bot.avatar, &bot.id, px(20.), cx)));
            }
        }
        if options.is_empty() {
            return composer;
        }
        let last = options.len() - 1;
        let selected = selected.min(last);
        let target = options[selected].1.to_string();
        let menu = div()
            .absolute()
            .left(px(44.))
            .bottom(relative(1.))
            .mb(layout::SPACE_1)
            .w(px(260.))
            .max_w(relative(0.8))
            .p_1()
            .flex()
            .flex_col()
            .rounded(layout::RADIUS)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .occlude()
            .children(options.into_iter().enumerate().map(|(index, (label, handle, avatar))| {
                let label = label.to_string();
                let handle = handle.to_string();
                Button::new(("mention-target", index))
                    .ghost()
                    .tab_stop(false)
                    .w_full()
                    .h(px(32.))
                    .px_2()
                    .when(index == selected, |button| button.bg(theme.list_active))
                    .accessibility_label(label.clone())
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_2)
                            .child(avatar)
                            .child(div().min_w_0().truncate().text_size(TEXT).child(label)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.insert_mention(&handle, window, cx)))
            }));

        div()
            .relative()
            .w_full()
            .child(composer)
            .child(deferred(menu))
            .capture_action(cx.listener(move |this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.mention_selection = Some(selected.saturating_sub(1));
                cx.notify();
            }))
            .capture_action(cx.listener(move |this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.mention_selection = Some((selected + 1).min(last));
                cx.notify();
            }))
            .capture_action(cx.listener(move |this, _: &Escape, _, cx| {
                cx.stop_propagation();
                this.mention_selection = None;
                cx.notify();
            }))
            .capture_action(cx.listener(move |this, enter: &Enter, window, cx| {
                if !enter.secondary && !enter.shift {
                    cx.stop_propagation();
                    this.insert_mention(&target, window, cx);
                }
            }))
            .into_any_element()
    }

    fn insert_mention(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.composer.read(cx);
        let text = input.value();
        let Some((mut range, _)) = mention_query(&text, input.cursor()) else { return };
        if text[range.end..].starts_with(' ') {
            range.end += 1;
        }
        self.mention_selection = None;
        self.composer.update(cx, |composer, cx| {
            composer.set_selected_range(range, cx);
            composer.replace(format!("@{name} "), window, cx);
        });
        cx.notify();
    }
}
