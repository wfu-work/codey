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

    fn sync_group_rows(&mut self, id: u64, cx: &Context<Self>) {
        let Some((rows, sigs)) = self.group_chat_rows(id, cx) else { return };
        if self.group_thread != Some(id) {
            self.group_thread = Some(id);
            self.group_follow = true;
            self.group_list.reset(sigs.len());
            self.group_list.set_follow_mode(FollowMode::Tail);
        } else {
            let old = self.group_sigs.len();
            let shared = old.min(sigs.len());
            for ix in (0..shared).filter(|&ix| self.group_sigs[ix] != sigs[ix]) {
                self.group_list.splice(ix..ix + 1, 1);
            }
            if old != sigs.len() {
                self.group_list.splice(shared..old, sigs.len() - shared);
            }
        }
        self.group_rows = rows;
        self.group_sigs = sigs;
    }

    fn group_chat_rows(&self, id: u64, cx: &Context<Self>) -> Option<(Vec<GroupChatRow>, Vec<u64>)> {
        use std::hash::{Hash as _, Hasher as _};

        let s = self.s();
        let thread = s.thread(id)?;
        let group = thread.group.as_ref()?;
        let is_group = thread.is_group_chat();
        let remote = thread.machine.is_some();
        let probe_rev = if remote { self.remote_probe_rev } else { 0 };
        let members: Vec<&Bot> = group.bots.iter().filter_map(|b| s.store.bot(b)).collect();
        let private_bot_avatar = (!is_group)
            .then(|| members.first().map(|b| b.avatar.as_str()))
            .flatten();
        let busy = self.hub.read(cx).group_busy(id);

        let mut rows = Vec::with_capacity(group.messages.len() + busy.len() + 2);
        let mut sigs = Vec::with_capacity(group.messages.len() + busy.len() + 2);

        if group.messages.is_empty() && is_group {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            0u8.hash(&mut h);
            thread.title.hash(&mut h);
            s.store.group_of(thread).map(|g| g.description.as_str()).hash(&mut h);
            for bot in &members {
                (&bot.id, &bot.name, &bot.avatar, &bot.description).hash(&mut h);
            }
            rows.push(GroupChatRow::Intro);
            sigs.push(h.finish());
        }

        let mut previous: Option<&GroupMessage> = None;
        let mut skip_next = false;
        for (ix, message) in group.messages.iter().enumerate() {
            if skip_next {
                skip_next = false;
                continue;
            }
            let is_new_topic = ix > 0 && group.topics.iter().skip(1).any(|topic| topic.from == ix);
            let divider = is_new_topic.then(|| t("New topic").to_string());
            if divider.is_some() {
                previous = None;
            }
            let follows = previous.is_some_and(|p| p.from == message.from && message.at.saturating_sub(p.at) < 300);
            let gap_px: f32 = if follows { 8. } else { 18. };

            let mut next_reply_ix = None;
            let show_sender;
            match &message.from {
                None if message.peer_from.is_some() => {
                    show_sender = false;
                    if group.messages.get(ix + 1).is_some_and(|next| {
                        next.from.is_some()
                            && next.direct_messages.is_empty()
                            && next.images.is_empty()
                    }) {
                        next_reply_ix = Some(ix + 1);
                        skip_next = true;
                    }
                }
                None if message.text.trim().is_empty() && message.images.is_empty() => continue,
                None => {
                    show_sender = false;
                }
                Some(_) => {
                    show_sender = is_group && !follows;
                }
            }

            let mut h = std::collections::hash_map::DefaultHasher::new();
            (1u8, ix, next_reply_ix, &divider, gap_px.to_bits(), show_sender).hash(&mut h);
            (
                &message.from,
                message.at,
                message.error,
                message.text.len(),
                message.images.len(),
                &message.task,
            )
                .hash(&mut h);

            match &message.from {
                None if message.peer_from.is_some() => {
                    if let Some(peer) = message.peer_from.as_ref() {
                        (&peer.name, &peer.avatar, &peer.bot_id).hash(&mut h);
                    }
                    self.collapsed_peer_cards
                        .contains(&format!("incoming-{id}-{ix}"))
                        .hash(&mut h);
                    if let Some(rep) = next_reply_ix.and_then(|r_ix| group.messages.get(r_ix)) {
                        (&rep.from, rep.error, rep.text.len()).hash(&mut h);
                    }
                }
                None => {
                    (self.copied == Some((id, ix))).hash(&mut h);
                    private_bot_avatar.hash(&mut h);
                    if remote && !message.images.is_empty() {
                        probe_rev.hash(&mut h);
                    }
                }
                Some(bot_id) => {
                    if let Some(bot) = members.iter().find(|b| &b.id == bot_id) {
                        (&bot.name, &bot.avatar).hash(&mut h);
                    }
                    let copied_in_row = self.copied.filter(|&(cid, k)| {
                        cid == id
                            && ((k >= 100_000 + ix * 64 && k < 100_000 + (ix + 1) * 64)
                                || (k >= 200_000 + ix * 64 && k < 200_000 + (ix + 1) * 64))
                    });
                    copied_in_row.hash(&mut h);
                    if let Some((member_id, range)) = s.bot_reply_turn(id, message)
                        && let Some(member) = s.thread(member_id)
                        && let Some(slice) = member.items.get(range.clone())
                    {
                        (member_id, range.start, range.end, slice.len()).hash(&mut h);
                        if let Some(first_work) = slice.iter().position(|item| {
                            !matches!(item, ChatItem::User(_) | ChatItem::Assistant(_) | ChatItem::TurnEnd { .. })
                        }) {
                            let key = (member_id, range.start + first_work);
                            self.worked.contains(&key).hash(&mut h);
                            if self.worked.contains(&key) {
                                for offset in 0..slice.len() {
                                    let item_key = (member_id, range.start + offset);
                                    (self.expanded.contains(&item_key), self.groups.get(&item_key)).hash(&mut h);
                                }
                            }
                        }
                    }
                    message.direct_messages.len().hash(&mut h);
                    for ex in &message.direct_messages {
                        (
                            &ex.id,
                            &ex.to_name,
                            ex.reply.as_ref().map(String::len),
                            ex.error.as_ref().map(String::len),
                            self.collapsed_peer_cards.contains(&ex.id),
                        )
                            .hash(&mut h);
                    }
                    if remote {
                        probe_rev.hash(&mut h);
                    }
                }
            }

            rows.push(GroupChatRow::Message {
                ix,
                next_reply_ix,
                divider,
                gap_px,
                show_sender,
            });
            sigs.push(h.finish());
            previous = Some(message);
        }

        for bot in busy.iter().filter_map(|b| members.iter().find(|m| &m.id == b)) {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (2u8, &bot.id, &bot.name, &bot.avatar, is_group, probe_rev).hash(&mut h);
            if let Some((member_id, range)) = s.bot_active_turn(id, &bot.id) {
                if let Some(exchanges) = s.bot_runtime.active_peer_exchanges.get(&member_id) {
                    exchanges.len().hash(&mut h);
                    for ex in exchanges {
                        (
                            &ex.id,
                            ex.reply.as_ref().map(String::len),
                            ex.error.as_ref().map(String::len),
                            self.collapsed_peer_cards.contains(&ex.id),
                        )
                            .hash(&mut h);
                    }
                }
                if let Some(slice) = s.thread(member_id).and_then(|m| m.items.get(range)) {
                    slice.len().hash(&mut h);
                    for item in slice {
                        (std::mem::discriminant(item), crate::threads::item_weight(item)).hash(&mut h);
                    }
                }
            }
            rows.push(GroupChatRow::Working {
                bot_id: bot.id.clone(),
            });
            sigs.push(h.finish());
        }

        rows.push(GroupChatRow::BottomSpacer);
        sigs.push(u64::MAX);
        Some((rows, sigs))
    }

    fn render_group_row(&self, chat_id: u64, row_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut container = div()
            .w_full()
            .min_w_0()
            .max_w(layout::CONTENT_MAX)
            .mx_auto()
            .px(layout::SPACE_6)
            .flex()
            .flex_col();
        if row_ix == 0 {
            container = container.pt(layout::SPACE_6);
        }

        let Some(row) = self.group_rows.get(row_ix) else {
            return container.h(layout::SPACE_6).into_any_element();
        };

        match row {
            GroupChatRow::BottomSpacer => container.h(layout::SPACE_6).into_any_element(),
            GroupChatRow::Intro => {
                let Some((title, description, members)) = ({
                    let s = self.s();
                    s.thread(chat_id).and_then(|thread| {
                        let group = thread.group.as_ref()?;
                        let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
                        let description = s.store.group_of(thread).map(|g| g.description.clone()).unwrap_or_default();
                        Some((thread.title.clone(), description, members))
                    })
                }) else {
                    return container.into_any_element();
                };
                container
                    .child(self.render_group_intro(&title, &description, &members, cx))
                    .into_any_element()
            }
            GroupChatRow::Message {
                ix,
                next_reply_ix,
                divider,
                gap_px,
                show_sender,
            } => {
                let (ix, next_reply_ix, gap_px, show_sender) = (*ix, *next_reply_ix, *gap_px, *show_sender);
                let Some((is_group, chat_machine, chat_workspace, members, message, next_reply)) = ({
                    let s = self.s();
                    s.thread(chat_id).and_then(|thread| {
                        let group = thread.group.as_ref()?;
                        let message = group.messages.get(ix)?.clone();
                        let next_reply = next_reply_ix.and_then(|r_ix| group.messages.get(r_ix).cloned());
                        let is_group = thread.is_group_chat();
                        let chat_machine = thread.machine.clone();
                        let chat_workspace = if chat_machine.is_none() {
                            thread.chat_workspace()
                        } else {
                            group
                                .folder
                                .clone()
                                .or_else(|| thread.project.clone())
                                .or_else(|| {
                                    let device = chat_machine.as_deref()?;
                                    let bot_id = thread.bot.as_deref()?;
                                    self.resolve_remote_bot_workspace(device, bot_id, cx)
                                })
                        };
                        let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
                        Some((is_group, chat_machine, chat_workspace, members, message, next_reply))
                    })
                }) else {
                    return container.into_any_element();
                };

                if let Some(label) = divider {
                    container = container.child(
                        div()
                            .when(ix > 0, |this| this.mt(px(22.)))
                            .when(ix == 0, |this| this.mb(px(18.)))
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_3)
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .child(div().flex_1().h(px(1.)).bg(theme.border))
                            .child(label.clone())
                            .child(div().flex_1().h(px(1.)).bg(theme.border)),
                    );
                }

                let private_bot = (!is_group).then(|| members.first()).flatten();
                let (user_bg, user_fg) = user_bubble_palette(private_bot, theme.is_dark());

                let element = match &message.from {
                    None if message.peer_from.is_some() => {
                        let peer = message.peer_from.as_ref().unwrap();
                        let responder_name = next_reply
                            .as_ref()
                            .and_then(|r| r.from.as_deref())
                            .and_then(|bid| members.iter().find(|b| b.id == bid).map(|b| b.name.as_str()))
                            .or_else(|| members.first().map(|b| b.name.as_str()))
                            .unwrap_or("Bot");
                        Some(self.render_incoming_peer_card(
                            chat_id,
                            ix,
                            peer,
                            &message,
                            next_reply.as_ref(),
                            responder_name,
                            cx,
                        ))
                    }
                    None if message.text.trim().is_empty() && message.images.is_empty() => None,
                    None => Some(self.render_bot_user_message(chat_id, ix, &message, user_bg, user_fg, cx)),
                    Some(bot) => self.render_bot_message(
                        chat_id,
                        ix,
                        &message,
                        members.iter().find(|b| &b.id == bot),
                        show_sender,
                        chat_machine.as_deref(),
                        chat_workspace.as_deref(),
                        cx,
                    ),
                };
                if let Some(element) = element {
                    container = container.child(div().when(ix > 0, |this| this.mt(px(gap_px))).child(element));
                }
                container.into_any_element()
            }
            GroupChatRow::Working { bot_id } => {
                let Some((is_group, chat_machine, chat_workspace, bot)) = ({
                    let s = self.s();
                    s.thread(chat_id).and_then(|thread| {
                        let group = thread.group.as_ref()?;
                        let bot = s.store.bot(bot_id)?.clone();
                        let is_group = thread.is_group_chat();
                        let chat_machine = thread.machine.clone();
                        let chat_workspace = if chat_machine.is_none() {
                            thread.chat_workspace()
                        } else {
                            group
                                .folder
                                .clone()
                                .or_else(|| thread.project.clone())
                                .or_else(|| {
                                    let device = chat_machine.as_deref()?;
                                    let bid = thread.bot.as_deref()?;
                                    self.resolve_remote_bot_workspace(device, bid, cx)
                                })
                        };
                        Some((is_group, chat_machine, chat_workspace, bot))
                    })
                }) else {
                    return container.into_any_element();
                };
                container
                    .child(self.render_bot_working(
                        chat_id,
                        &bot,
                        is_group,
                        chat_machine.as_deref(),
                        chat_workspace.as_deref(),
                        cx,
                    ))
                    .into_any_element()
            }
        }
    }

    /// A bot or group chat: what was said, who is answering, and the composer.
    pub(crate) fn render_group_chat(&mut self, id: u64, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        if self.s().thread(id).and_then(|t| t.group.as_ref()).is_none() {
            return div().into_any_element();
        }
        self.sync_group_rows(id, cx);

        let rows = list(
            self.group_list.clone(),
            cx.processor(move |this: &mut Self, row_ix: usize, _window, cx| {
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(this.render_group_row(id, row_ix, cx))
                    .into_any_element()
            }),
        )
        .size_full();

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
                            this.group_list.set_follow_mode(FollowMode::Tail);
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
                    .id("group-messages")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .child(rows)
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
                    .child(self.composer_view.clone()),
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
                    if matches!(
                        item,
                        ChatItem::Approval { decision: None, .. }
                            | ChatItem::Question { resolved_by: None, .. }
                    ) {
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

    /// Collapsible card for an *incoming* private message received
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
                this.notify_composer(cx);
            }))
            .capture_action(cx.listener(move |this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.mention_selection = Some((selected + 1).min(last));
                this.notify_composer(cx);
            }))
            .capture_action(cx.listener(move |this, _: &Escape, _, cx| {
                cx.stop_propagation();
                this.mention_selection = None;
                this.composer_mention_active = false;
                this.notify_composer(cx);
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
        self.composer_mention_active = false;
        self.composer.update(cx, |composer, cx| {
            composer.set_selected_range(range, cx);
            composer.replace(format!("@{name} "), window, cx);
        });
        self.notify_composer(cx);
    }
}
