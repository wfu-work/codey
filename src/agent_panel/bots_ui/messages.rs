//! Message bubble rendering for bot chats, group messages, and peer exchange cards.

use super::*;

impl AgentPanel {
    pub(super) fn render_bot_user_message(
        &self,
        chat_id: u64,
        ix: usize,
        message: &GroupMessage,
        bubble_bg: Hsla,
        bubble_fg: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let copy_key = (chat_id, ix);
        let copied = self.copied == Some(copy_key);
        let text = message.text.clone();
        let has_text = !text.trim().is_empty();
        let images = message.images.clone();
        let task = message.task.clone();
        let im_source = message.im_source.clone();
        let row_group = SharedString::from(format!("bot-user-row-{ix}"));

        let hover_actions = (has_text || !images.is_empty()).then(|| {
            let resend_text = text.clone();
            let resend_images = images.clone();
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(2.))
                .invisible()
                .group_hover(row_group.clone(), |this| this.visible())
                .when(has_text, |this| {
                    let copy_text = text.clone();
                    this.child(
                        Button::new(("copy-bot-user-message", ix))
                            .ghost()
                            .small()
                            .text_color(theme.muted_foreground)
                            .app_icon(if copied { IconName::Check } else { IconName::Copy })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                this.copied = Some(copy_key);
                                cx.notify();
                            }))
                            .app_tooltip(t("Copy")),
                    )
                })
                .child(
                    Button::new(("resend-bot-user-message", ix))
                        .ghost()
                        .small()
                        .text_color(theme.muted_foreground)
                        .app_icon(IconName::RotateCcw)
                        .accessibility_label(t("Resend"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let (machine, _) = this.thread_location(chat_id);
                            this.attachments.clone_from(&resend_images);
                            this.remote_attachments.clear();
                            if let Some(device) = machine {
                                for path in &this.attachments {
                                    this.remote_attachments.insert(path.clone(), device.clone());
                                }
                            }
                            this.composer.update(cx, |composer, cx| {
                                composer.set_value(resend_text.clone(), window, cx);
                                composer.focus(window, cx);
                            });
                            cx.notify();
                        }))
                        .app_tooltip(t("Resend")),
                )
        });

        div()
            .id(("bot-user-message", ix))
            .group(row_group)
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .gap(layout::SPACE_2)
            .when_some(im_source, |this, src| {
                let channel = src.channel_label();
                let label = if !src.sender_name.trim().is_empty() && src.channel != "wechat" {
                    format!("{} · {}", src.sender_name.trim(), channel)
                } else {
                    format!("{} · {}", t("You"), channel)
                };
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(rems(0.78))
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
            })
            .when_some(task, |this, task_id| {
                let title = self.s().store.tasks.iter().find(|t| t.id == task_id).map(|t| t.title.clone());
                this.child(
                    div()
                        .id(("bot-user-task", ix))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .cursor_pointer()
                        .hover(|this| this.text_color(theme.foreground))
                        .child(Icon::new(IconName::CalendarClock).size(ICON))
                        .child(match title {
                            Some(title) => tf("Scheduled task · {title}", &[("title", title)]),
                            None => t("Scheduled task (deleted)").to_string(),
                        })
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(super::super::AgentPanelEvent::OpenTask(task_id.clone())))),
                )
            })
            .when(!images.is_empty(), |this| {
                let (machine, _) = self.thread_location(chat_id);
                let resolved = self.resolve_attachment_items(&images, machine.as_deref(), cx);
                this.child(super::super::render_attachment_items(
                    "bot-user-image",
                    ix,
                    &resolved,
                    true,
                    (360., 260.),
                    machine,
                    cx.entity().downgrade(),
                    &theme,
                ))
            })
            .when(has_text, |this| {
                this.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(6.))
                        .children(hover_actions)
                        .child(
                            div()
                                .max_w(relative(0.80))
                                .px(px(16.))
                                .py(px(9.))
                                .rounded(px(18.))
                                .bg(bubble_bg)
                                .text_color(bubble_fg)
                                .text_size(TEXT)
                                .line_height(relative(1.55))
                                .child(gpui_kit::base::SelectableText::new(("bot-user-text", ix), text.clone())),
                        ),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_bot_message(
        &self,
        chat_id: u64,
        ix: usize,
        message: &GroupMessage,
        bot: Option<&Bot>,
        show_sender: bool,
        machine: Option<&str>,
        workspace: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let panel = cx.entity().downgrade();
        let state = self.s();
        let is_group_chat = state.thread(chat_id).is_some_and(Thread::is_group_chat);
        let bot_id_for_err = bot.map(|b| b.id.clone());
        let remote = machine.is_some();
        let source = state.bot_reply_turn(chat_id, message).and_then(|(id, range)| {
            state.thread(id).map(|member| (member, range))
        });
        let (mut images, mut file_cards, duration_ms, scope) = source
            .as_ref()
            .and_then(|(member, range)| member.items.get(range.clone()))
            .map(|slice| {
                let mut imgs = Vec::new();
                let mut files = Vec::new();
                let mut ms = None;
                for item in slice {
                    match item {
                        ChatItem::Tool { .. } => {
                            for img in super::super::generated_tool_images(item) {
                                super::super::push_unique_file(&mut imgs, img, remote);
                            }
                            super::super::collect_written_file_from_item(item, workspace, remote, &mut files);
                        }
                        ChatItem::TurnEnd { ms: turn_ms, .. } => ms = *turn_ms,
                        _ => {}
                    }
                }
                let scope = super::super::TurnGenerationScope::from_slice(slice, Some(message.at), ms, false);
                (imgs, files, ms, scope)
            })
            .unwrap_or_default();
        for image in &message.images {
            if !images.contains(image) {
                images.push(image.clone());
            }
        }

        let is_error = message.error || crate::threads::provider_error(&message.text).is_some();
        let (mut bubbles, full_copy_text) = if is_error {
            let err = if message.error {
                super::super::display_error(&message.text)
            } else {
                crate::threads::provider_error(&message.text).unwrap_or_default()
            };
            let trimmed = err.trim().to_string();
            let list = if trimmed.is_empty() { Vec::new() } else { vec![trimmed.clone()] };
            (list, trimmed)
        } else {
            let from_turn = source
                .as_ref()
                .and_then(|(member, range)| member.items.get(range.clone()))
                .map(turn_bubbles)
                .filter(|parts| !parts.is_empty());
            match from_turn {
                Some(parts) => {
                    let clean = parts.join("\n\n");
                    (parts, clean)
                }
                None => {
                    let raw = super::super::without_control_lines_for_bubbles(&message.text);
                    let bubbles = bots::split_bubbles(&raw);
                    let clean = bots::strip_bubble_tags(&raw);
                    (bubbles, clean)
                }
            }
        };
        let mut remote_images: Vec<super::super::AttachmentItem> = Vec::new();
        if !is_error {
            prepare_reply_bubbles(&mut bubbles, workspace, remote, scope, &mut images, &mut file_cards);
            if let Some(device) = machine {
                let refs: Vec<&str> = bubbles.iter().map(String::as_str).collect();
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
        }
        let mut image_items = self.resolve_attachment_items(&images, machine, cx);
        for item in remote_images {
            if !image_items.iter().any(|existing| existing.target == item.target) {
                image_items.push(item);
            }
        }
        let has_text = !bubbles.is_empty();
        // Keep the work fold for turns that produced only tool activity.
        let fallback_work = (!has_text && image_items.is_empty() && file_cards.is_empty())
            .then(|| {
                source.as_ref().and_then(|(member, range)| {
                    self.render_member_work(member, range.clone(), false, cx)
                })
            })
            .flatten();
        drop(state);
        if !has_text
            && image_items.is_empty()
            && file_cards.is_empty()
            && fallback_work.is_none()
            && message.direct_messages.is_empty()
        {
            return None;
        }

        let total_bubbles = bubbles.len();
        let timestamp_label = clock_time(message.at);
        let meta_label = match duration_ms {
            Some(ms) if ms >= 1000 => format!("{} · {}", timestamp_label, super::super::worked_for(Some(ms))),
            _ => timestamp_label,
        };

        let image_strip = (!image_items.is_empty()).then(|| {
            super::super::render_attachment_items(
                "bot-tool-image",
                ix,
                &image_items,
                false,
                (360., 260.),
                machine.map(str::to_string),
                panel.clone(),
                &theme,
            )
        });
        let file_card_strip = (!file_cards.is_empty()).then(|| {
            div().w_full().max_w(relative(0.84)).child(super::super::render_file_cards(
                "bot-file-card",
                ix,
                &file_cards,
                machine.map(str::to_string),
                workspace,
                panel.clone(),
                &theme,
            ))
        });

        let bubble_stack = has_text.then(|| {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(6.))
                .children(bubbles.into_iter().enumerate().map(|(seg_ix, segment)| {
                    let row_group = SharedString::from(format!("bot-b-{ix}-{seg_ix}"));
                    let copy_key = (chat_id, 100_000 + ix * 64 + seg_ix);
                    let copied = self.copied == Some(copy_key);
                    let seg_copy = segment.clone();
                    let menu_seg_copy = segment.clone();
                    let menu_full_copy = full_copy_text.clone();
                    let menu_meta = meta_label.clone();
                    let panel_for_menu = panel.clone();

                    let err_bot_id = bot_id_for_err.clone();
                    let bubble: AnyElement = if is_error {
                        let show_switch = !is_group_chat || err_bot_id.is_some();
                        div()
                            .max_w(relative(0.80))
                            .px(px(14.))
                            .py(px(10.))
                            .rounded(px(16.))
                            .bg(theme.danger.opacity(0.1))
                            .border_1()
                            .border_color(theme.danger.opacity(0.3))
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap(layout::SPACE_2)
                            .child(
                                div()
                                    .w_full()
                                    .text_size(TEXT)
                                    .line_height(relative(1.55))
                                    .text_color(theme.danger)
                                    .child(gpui_kit::base::SelectableText::new(("bot-err", ix * 64 + seg_ix), segment)),
                            )
                            .when(show_switch, |this| {
                                this.child(
                                    Button::new(("bot-err-switch-model", ix * 64 + seg_ix))
                                        .outline()
                                        .small()
                                        .text_color(theme.foreground)
                                        .app_icon(IconName::ArrowLeftRight)
                                        .app_label(t("Switch agent and model"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if is_group_chat {
                                                if let Some(id) = err_bot_id.clone() {
                                                    this.open_bot_dialog(Some(id), window, cx);
                                                }
                                            } else {
                                                this.request_model_picker(window, cx);
                                            }
                                        })),
                                )
                            })
                            .into_any_element()
                    } else {
                        render_markdown_bubble(
                            ("bot-bubble", ix * 64 + seg_ix),
                            &segment,
                            true,
                            machine.map(str::to_string),
                            workspace,
                            panel.clone(),
                            cx,
                        )
                        .into_any_element()
                    };

                    div()
                        .id(("bot-bubble-row", ix * 64 + seg_ix))
                        .group(row_group.clone())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(bubble)
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(2.))
                                .invisible()
                                .group_hover(row_group, |this| this.visible())
                                .child(
                                    Button::new(("copy-bot-bubble", ix * 64 + seg_ix))
                                        .ghost()
                                        .small()
                                        .text_color(theme.muted_foreground)
                                        .app_icon(if copied { IconName::Check } else { IconName::Copy })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(seg_copy.clone()));
                                            this.copied = Some(copy_key);
                                            cx.notify();
                                        }))
                                        .app_tooltip(t("Copy")),
                                )
                                .child(
                                    Button::new(("more-bot-bubble", ix * 64 + seg_ix))
                                        .ghost()
                                        .small()
                                        .text_color(theme.muted_foreground)
                                        .app_icon(IconName::Ellipsis)
                                        .dropdown_menu(move |menu, _, _| {
                                            let seg = menu_seg_copy.clone();
                                            let full = menu_full_copy.clone();
                                            let p1 = panel_for_menu.clone();
                                            let p2 = panel_for_menu.clone();
                                            let menu = menu.item(
                                                crate::style::menu_item_with_icon(t("Copy"), IconName::Copy).on_click(
                                                    move |_, _, cx| {
                                                        cx.write_to_clipboard(ClipboardItem::new_string(seg.clone()));
                                                        let _ = p1.update(cx, |this, cx| {
                                                            this.copied = Some(copy_key);
                                                            cx.notify();
                                                        });
                                                    },
                                                ),
                                            );
                                            let menu = if total_bubbles > 1 {
                                                menu.item(
                                                    crate::style::menu_item_with_icon(t("Copy full reply"), IconName::Copy)
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(ClipboardItem::new_string(full.clone()));
                                                            let _ = p2.update(cx, |this, cx| {
                                                                this.copied = Some(copy_key);
                                                                cx.notify();
                                                            });
                                                        }),
                                                )
                                            } else {
                                                menu
                                            };
                                            menu.separator().label(menu_meta.clone())
                                        }),
                                ),
                        )
                }))
        });

        let peer_cards = (!message.direct_messages.is_empty()).then(|| {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(6.))
                .children(
                    message
                        .direct_messages
                        .iter()
                        .enumerate()
                        .map(|(ex_ix, ex)| self.render_peer_exchange_card(ex, &format!("msg-{ix}"), ex_ix, cx)),
                )
        });

        let row = div()
            .id(("group-message", ix))
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(6.))
            .when(show_sender, |this| this.child(bot_sender_header(bot, cx)))
            .children(peer_cards)
            .when_some(fallback_work, |this, work| {
                this.child(div().w_full().max_w(relative(0.80)).min_w_0().child(work))
            })
            .children(bubble_stack)
            .children(image_strip)
            .children(file_card_strip);
        Some(row.into_any_element())
    }

    /// Collapsible card showing a private peer message sent during
    /// a bot's turn (both the outgoing request and the peer's reply).
    pub(super) fn render_peer_exchange_card(
        &self,
        exchange: &bots::PeerExchange,
        key_prefix: &str,
        idx: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let collapsed = self.collapsed_peer_cards.contains(&exchange.id);
        let toggle_id = exchange.id.clone();
        let target_chat_id = exchange.target_chat_id;
        let to_avatar = exchange.to_avatar.as_deref().unwrap_or("🤖");
        let to_seed = exchange.to_bot_id.as_deref().unwrap_or(exchange.to_name.as_str());
        let card_id = SharedString::from(format!("peer-card-{key_prefix}-{idx}-{}", exchange.id));

        div()
            .id(card_id)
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
                    .id(SharedString::from(format!("peer-toggle-{key_prefix}-{idx}-{}", exchange.id)))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .hover(|this| this.text_color(theme.foreground))
                    .child(Icon::new(IconName::Lock).size(px(12.)))
                    .child(tf("Sent private message to {name}", &[("name", exchange.to_name.clone())]))
                    .child(Icon::new(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown }).size(px(12.)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.collapsed_peer_cards.remove(&toggle_id) {
                            this.collapsed_peer_cards.insert(toggle_id.clone());
                        }
                        cx.notify();
                    })),
            )
            .when(!collapsed, |this| {
                let to_row = div()
                    .id(SharedString::from(format!("peer-jump-{key_prefix}-{idx}-{}", exchange.id)))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .when(target_chat_id.is_some(), |el| {
                        el.cursor_pointer().hover(|h| h.text_color(theme.foreground))
                    })
                    .child(t("To"))
                    .child(bots::avatar(to_avatar, to_seed, px(18.), cx))
                    .child(div().font_weight(FontWeight::MEDIUM).text_color(theme.foreground).child(exchange.to_name.clone()))
                    .when_some(target_chat_id, |el, cid| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            this.select_thread(cid, window, cx);
                        }))
                    });

                let reply_block = match (&exchange.reply, &exchange.error) {
                    (Some(reply), None) => div()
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
                                .child(tf("↳ {name} replied", &[("name", exchange.to_name.clone())])),
                        )
                        .child(
                            div()
                                .text_size(TEXT)
                                .line_height(relative(1.5))
                                .text_color(theme.foreground)
                                .child(gpui_kit::base::SelectableText::new(
                                    SharedString::from(format!("peer-reply-{key_prefix}-{idx}-{}", exchange.id)),
                                    reply.clone(),
                                )),
                        ),
                    (_, Some(err)) => div()
                        .w_full()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(10.))
                        .bg(theme.danger.opacity(0.08))
                        .text_xs()
                        .text_color(theme.danger)
                        .child(tf("↳ {name} failed: {error}", &[("name", exchange.to_name.clone()), ("error", err.clone())])),
                    (None, None) => div()
                        .w_full()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(10.))
                        .bg(theme.secondary.opacity(0.35))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tf("↳ Waiting for {name}…", &[("name", exchange.to_name.clone())])),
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
                        .child(to_row)
                        .child(
                            div()
                                .text_size(TEXT)
                                .line_height(relative(1.5))
                                .text_color(theme.foreground)
                                .child(gpui_kit::base::SelectableText::new(
                                    SharedString::from(format!("peer-query-{key_prefix}-{idx}-{}", exchange.id)),
                                    exchange.query.clone(),
                                )),
                        )
                        .child(reply_block),
                )
            })
            .into_any_element()
    }

}
