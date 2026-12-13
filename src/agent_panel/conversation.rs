//! Main conversation view, question rail, turn bodies, and chat item rendering.

use super::*;

impl AgentPanel {
    // ---- Conversation -------------------------------------------------------

    pub fn render_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.report();
        // A bot's private chat and a group chat share the conversation view.
        if let Some(id) = self.active_thread().filter(|t| t.group.is_some()).map(|t| t.id) {
            return self.render_group_chat(id, window, cx);
        }
        let (id, target) = {
            let thread = self.active_thread()
                .filter(|t| !t.items.is_empty() || self.s().pending_prompts.contains_key(&t.id));
            (thread.as_ref().map(|t| t.id), self.project_target(thread.as_deref()))
        };
        if let Some(active_id) = self.active {
            let (unloaded, loading, error) = {
                let s = self.s();
                (
                    s.is_remote_unloaded(active_id),
                    s.remote.loading.contains(&active_id),
                    s.remote.errors.get(&active_id).cloned(),
                )
            };
            if unloaded {
                self.poll_project_git(target, cx);
                if !loading && error.is_none() {
                    self.request_remote_thread(active_id, false);
                }
                return self.render_remote_loading(active_id, error, cx);
            }
        }
        self.poll_project_git(target, cx);
        let theme = cx.theme().clone();
        let Some(id) = id else {
            return self.render_empty(window, cx);
        };
        self.sync_chat_rows(id);

        // Only the rows in view (and a margin) are laid out; the rest keep
        // the height they were last measured at.
        let rows = list(
            self.chat_list.clone(),
            // Each row is laid out on its own, so `mx_auto` inside has no
            // parent to center against: a full-width row centers it.
            cx.processor(|this: &mut Self, ix: usize, window, cx| {
                div().w_full().flex().justify_center().child(this.render_chat_row(ix, window, cx)).into_any_element()
            }),
        )
        .size_full();

        let composer = self.composer_view.clone();
        let latest_presence = gpui_kit::base::Presence::new("jump-to-latest-presence", !self.follow)
            .transition(if !self.follow {
                crate::motion::tokens::popup_enter()
            } else {
                crate::motion::tokens::popup_exit()
            })
            .sample(window, cx);

        use crate::motion::MotionExt as _;
        div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(
                div()
                    .id("messages")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        div()
                            .size_full()
                            .child(rows)
                            .enter_slide_y(("thread-enter", id), crate::motion::tokens::SLIDE_CONTENT_Y),
                    )
                    .child(self.measure_rail_room(cx))
                    .children(self.render_question_rail(cx)),
            )
            .when(latest_presence.should_render(), |this| {
                let p = latest_presence.progress;
                // Back to the newest message, and following it again.
                this.child(
                    div().w_full().flex_none().flex().justify_center().h(px(0.)).child(
                        div()
                            .id("jump-to-latest")
                            .mt(px(-44. + 10. * (1.0 - p)))
                            .h(px(30.))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_1)
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.popover)
                            .shadow_sm()
                            .opacity(p)
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .cursor_pointer()
                            .hover(|this| this.text_color(theme.foreground))
                            .child(Icon::new(IconName::ArrowDown).size(ICON))
                            .child(t("Latest"))
                            .on_click(cx.listener(|this, _, _, cx| this.pin_to_bottom(cx))),
                    ),
                )
            })
            .child(
                div()
                    .w_full()
                    .max_w(layout::CONTENT_MAX)
                    .mx_auto()
                    .px(layout::SPACE_6)
                    .pb(layout::SPACE_4)
                    .flex_none()
                    .child(composer),
            )
            .into_any_element()
    }

    /// The questions asked in the conversation shown, as (row, question on
    /// one line, the first paragraph of its answer as Markdown).
    pub(super) fn rail_questions(&self) -> Vec<(usize, String, String)> {
        let Some(thread) = self.active_thread() else { return Vec::new() };
        let one_line = |text: &str, max: usize| {
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            match flat.char_indices().nth(max) {
                Some((cut, _)) => format!("{}…", &flat[..cut]),
                None => flat,
            }
        };
        self.chat_turns
            .iter()
            .enumerate()
            .filter_map(|(row, turn)| {
                let ChatItem::User(message) = thread.items.get(turn.user?)? else { return None };
                let question = if message.text.trim().is_empty() && !message.images.is_empty() {
                    "🖼".to_string()
                } else {
                    one_line(&message.text, 80)
                };
                let answer = turn
                    .visible
                    .iter()
                    .chain(turn.work.iter().rev())
                    .find_map(|&ix| match thread.items.get(ix) {
                        Some(ChatItem::Assistant(text)) => first_paragraph(&without_control_lines(text)),
                        _ => None,
                    })
                    .unwrap_or_default();
                Some((row, question, answer))
            })
            .collect()
    }

    /// A mark per question down the transcript's left edge, the one in view
    /// drawn longer: pointing at one shows the question and the start of its
    /// answer, clicking one scrolls to it.
    pub(super) fn render_question_rail(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // A narrow transcript has no margin beside its text: the marks would
        // sit on it.
        if !self.rail_fits {
            return None;
        }
        let questions = self.rail_questions();
        if questions.len() < 2 {
            return None;
        }
        let theme = cx.theme().clone();
        // The question whose turn the view's top is in.
        let current = questions.iter().rposition(|(row, _, _)| *row <= self.chat_top).unwrap_or(0);
        // Many questions pack closer, so the rail stays short.
        let slot = px((360. / questions.len() as f32).clamp(4., 12.));
        let marks = questions.into_iter().enumerate().map(|(n, (row, question, answer))| {
            let here = n == current;
            let hovered = self.rail_hover == Some(row);
            div()
                .id(("question-mark", row))
                .relative()
                .w(px(24.))
                .h(slot)
                .flex()
                .items_center()
                .cursor_pointer()
                .child(
                    div()
                        .h(px(2.))
                        .w(px(if here || hovered { 16. } else { 8. }))
                        .rounded_full()
                        .bg(if here || hovered { theme.foreground } else { theme.muted_foreground.opacity(0.4) }),
                )
                .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                    if *hovering {
                        this.rail_hover = Some(row);
                    } else if this.rail_hover == Some(row) {
                        this.rail_hover = None;
                    }
                    cx.notify();
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.follow = false;
                    this.chat_list.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.) });
                    cx.notify();
                }))
                .when(hovered, |this| {
                    this.child(
                        div()
                            .absolute()
                            .left(px(28.))
                            .top(px(-12.))
                            .w(px(320.))
                            .p(layout::SPACE_3)
                            .flex()
                            .flex_col()
                            .gap(layout::SPACE_1)
                            .rounded(layout::RADIUS)
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.popover)
                            .shadow_md()
                            .text_size(TEXT)
                            .child(
                                div()
                                    .text_color(theme.foreground)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(question),
                            )
                            .when(!answer.is_empty(), |this| {
                                // At most three lines: clamped with an ellipsis,
                                // and cut at that height whatever block it is.
                                this.child(
                                    div()
                                        .text_color(theme.muted_foreground)
                                        .line_height(relative(1.6))
                                        .line_clamp(3)
                                        .max_h(rems(1.6 * 3.))
                                        .overflow_hidden()
                                        .child(crate::style::markdown(
                                            ("rail-answer", row),
                                            answer.clone(),
                                            cx,
                                        )),
                                )
                            }),
                    )
                })
        });
        Some(
            div()
                .absolute()
                .left(layout::SPACE_3)
                .top_0()
                .bottom_0()
                .flex()
                .flex_col()
                .justify_center()
                .child(div().flex().flex_col().children(marks))
                .into_any_element(),
        )
    }

    /// Notes, as the transcript is laid out, whether the question rail fits
    /// beside its text column; drawing nothing.
    pub(super) fn measure_rail_room(&self, cx: &mut Context<Self>) -> AnyElement {
        // The rail and a gap, on each side of the centered column.
        let needed = layout::CONTENT_MAX + layout::SPACE_6 * 2.;
        let panel = cx.entity().downgrade();
        let fits = self.rail_fits;
        div()
            .absolute()
            .inset_0()
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let now = bounds.size.width >= needed;
                        if now != fits {
                            panel
                                .update(cx, |this, cx| {
                                    this.rail_fits = now;
                                    if !now {
                                        this.rail_hover = None;
                                    }
                                    cx.notify();
                                })
                                .ok();
                        }
                    },
                    |_, _, _, _| {},
                )
                .size_full(),
            )
            .into_any_element()
    }

    /// Bring the transcript's rows up to date with thread `id`: one per
    /// turn, then the "Working…" line while it runs, then a bottom margin.
    /// Rows whose signature changed are measured again; the others keep
    /// their height, so a growing reply touches one row.
    pub(super) fn sync_chat_rows(&mut self, id: u64) {
        let Some((turns, sigs)) = self.chat_rows(id) else { return };
        if self.chat_thread != Some(id) {
            self.chat_thread = Some(id);
            self.chat_top = 0;
            self.rail_hover = None;
            self.chat_list.reset(sigs.len());
            if self.follow {
                self.chat_list.set_follow_mode(FollowMode::Tail);
            }
        } else {
            let old = self.chat_sigs.len();
            let shared = old.min(sigs.len());
            for ix in (0..shared).filter(|&ix| self.chat_sigs[ix] != sigs[ix]) {
                self.chat_list.splice(ix..ix + 1, 1);
            }
            if old != sigs.len() {
                self.chat_list.splice(shared..old, sigs.len() - shared);
            }
        }
        self.chat_turns = turns;
        self.chat_sigs = sigs;
    }

    pub(super) fn chat_rows(&self, id: u64) -> Option<(Vec<Turn>, Vec<u64>)> {
        use std::hash::{Hash as _, Hasher as _};
        let s = self.s();
        let thread = s.thread(id)?;
        let running = s.running.contains(&id);
        let turns = split_turns(&thread.items);
        let last = turns.len().saturating_sub(1);
        let mut sigs: Vec<u64> = turns
            .iter()
            .enumerate()
            .map(|(n, turn)| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                let is_latest = n == last;
                let live = is_latest && running && turn.end.is_none();
                let probe_rev = if thread.machine.is_some() { self.remote_probe_rev } else { 0 };
                (n, turn.user, live, is_latest, running, turn.end, turn.ms, probe_rev, self.choice_card_rev, self.ui_card_rev).hash(&mut h);
                for &ix in turn.user.iter().chain(&turn.work).chain(&turn.visible) {
                    let item = &thread.items[ix];
                    (ix, std::mem::discriminant(item), crate::threads::item_weight(item)).hash(&mut h);
                    let key = (id, ix);
                    (
                        self.expanded.contains(&key),
                        self.groups.get(&key),
                        self.worked.contains(&key),
                        self.copied == Some(key),
                    )
                        .hash(&mut h);
                }
                h.finish()
            })
            .collect();
        if running {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            let status = s
                .notes
                .get(&id)
                .cloned()
                .unwrap_or_else(|| live_turn_status(&thread.items, turns.last(), self.project.as_deref()));
            (u64::MAX - 1, status).hash(&mut h);
            sigs.push(h.finish());
        }
        sigs.push(u64::MAX);
        Some((turns, sigs))
    }

    /// One row of the transcript: a turn, the "Working…" line, or the
    /// bottom margin.
    pub(super) fn render_chat_row(&self, n: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut row = div()
            .w_full()
            .min_w_0()
            .max_w(layout::CONTENT_MAX)
            .mx_auto()
            .px(layout::SPACE_6)
            .flex()
            .flex_col();
        let Some(thread) = self.active_thread() else { return row.into_any_element() };
        let running = self.s().running.contains(&thread.id);
        let Some(turn) = self.chat_turns.get(n) else {
            if running && n == self.chat_turns.len() {
                let status = self
                    .s()
                    .notes
                    .get(&thread.id)
                    .cloned()
                    .unwrap_or_else(|| live_turn_status(&thread.items, self.chat_turns.last(), self.project.as_deref()));
                return row
                    .child(
                        div()
                            .mt(px(16.))
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(TEXT)
                            .text_color(cx.theme().muted_foreground)
                            .child(ShimmerText::new(status).id("working")),
                    )
                    .into_any_element();
            }
            return row.h(layout::SPACE_6).into_any_element();
        };
        if n == 0 {
            row = row.pt(layout::SPACE_6);
        }
        let mut first = n == 0;
        if let Some(user) = turn.user {
            row = row.child(
                div()
                    .when(!first, |this| this.mt(px(40.)))
                    .child(self.render_item(thread.id, user, &thread.items[user], false, cx)),
            );
            first = false;
        }
        let is_latest = n + 1 == self.chat_turns.len();
        let live = is_latest && running && turn.end.is_none();
        let next_user_text = self.chat_turns.get(n + 1).and_then(|next| {
            next.user.and_then(|ix| match thread.items.get(ix) {
                Some(ChatItem::User(msg)) => Some(msg.text.as_str()),
                _ => None,
            })
        });
        row = self.render_turn_body(row, &thread, turn, live, is_latest, first, next_user_text, Some(window), cx);
        if let Some(end) = turn.end {
            row = row.child(self.render_turn_actions(thread.id, &thread.items, turn, end, cx));
        }
        row.into_any_element()
    }

    /// A chat owns the published reply; its member owns the tools, images
    /// and approvals. Render those against the member's real item indices.
    pub(super) fn render_member_work(
        &self,
        member: &Thread,
        range: std::ops::Range<usize>,
        live: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let start = range.start;
        let work = Turn::member_work(&member.items, range)?;
        let key = SharedString::from(format!("member-work-{}-{start}", member.id));
        let body = self.render_turn_body(
            div().w_full().min_w_0().flex().flex_col(),
            member,
            &work,
            live,
            false,
            true,
            None,
            None,
            cx,
        );
        Some(div().id(key).min_w_0().child(body).into_any_element())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_turn_body(
        &self,
        mut row: Div,
        thread: &Thread,
        turn: &Turn,
        live: bool,
        is_latest: bool,
        first: bool,
        next_user_text: Option<&str>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let (machine, workspace) = self.thread_location(thread.id);
        let ui_card_items: Vec<(usize, Vec<MessageSegment>)> = if !live {
            turn.visible
                .iter()
                .copied()
                .filter_map(|ix| {
                    let ChatItem::Assistant(text) = thread.items.get(ix)? else {
                        return None;
                    };
                    if crate::threads::provider_error(text).is_some() {
                        return None;
                    }
                    let clean = without_control_lines(text);
                    has_ui_cards(&clean).then(|| (ix, split_message_ui_segments(&clean)))
                })
                .collect()
        } else {
            Vec::new()
        };
        let visible_without_ui: Vec<usize> = turn
            .visible
            .iter()
            .copied()
            .filter(|&ix| !ui_card_items.iter().any(|(ui_ix, _)| *ui_ix == ix))
            .collect();
        let has_work = turn.work.iter().any(|&ix| !is_hidden(&thread.items[ix]));
        if live || !has_work {
            // In progress: everything in order, the newest steps open.
            let mut ixs: Vec<usize> = turn.work.iter().chain(&visible_without_ui).copied().collect();
            ixs.sort_unstable();
            row = row.children(self.render_blocks(thread.id, &thread.items, &ixs, first, live, cx));
        } else {
            // Done: the work folds under "Worked for …"; the answer stays.
            let key = (thread.id, turn.work[0]);
            let open = self.worked.contains(&key);
            let toggled = self.worked_toggled.contains(&key);
            let chevron: AnyElement = if toggled {
                Icon::new(IconName::ChevronRight)
                    .size(ICON)
                    .with_animation(
                        ("worked-chevron", turn.work[0] * 2 + usize::from(open)),
                        Animation::new(crate::motion::tokens::TACTILE)
                            .with_easing(gpui_kit::base::animation::ease_out_cubic),
                        move |icon, delta| {
                            let turns = if open { 0.25 * delta } else { 0.25 * (1.0 - delta) };
                            icon.transform(Transformation::rotate(percentage(turns)))
                        },
                    )
                    .into_any_element()
            } else {
                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(ICON)
                    .into_any_element()
            };
            row = row.child(
                div()
                    .id(("worked", turn.work[0]))
                    .when(!first, |this| this.mt(px(16.)))
                    .pb(px(6.))
                    .flex()
                    .items_center()
                    .gap(layout::SPACE_2)
                    .border_b_1()
                    .border_color(theme.border)
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme.foreground))
                    .child(worked_for(turn.ms))
                    .child(chevron)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.worked_toggled.insert(key);
                        if !this.worked.remove(&key) {
                            this.worked.insert(key);
                        }
                        cx.notify();
                    })),
            );
            if open {
                use crate::motion::MotionExt as _;
                row = row.child(
                    div()
                        .flex()
                        .flex_col()
                        .children(self.render_blocks(thread.id, &thread.items, &turn.work, false, false, cx))
                        .enter_panel(("worked-body", turn.work[0])),
                );
            }
            row = row.children(self.render_blocks(thread.id, &thread.items, &visible_without_ui, false, false, cx));
        }
        let can_resume = is_latest && !live && !self.s().running.contains(&thread.id);
        if !ui_card_items.is_empty() {
            let panel = cx.entity().downgrade();
            for (ix, segments) in &ui_card_items {
                for (seg_ix, seg) in segments.iter().enumerate() {
                    match seg {
                        MessageSegment::Markdown(md_text) => {
                            let md = bind_markdown_links(
                                crate::style::markdown(
                                    ("uimd", ix * 64 + seg_ix),
                                    md_text.clone(),
                                    cx,
                                )
                                .selectable(true),
                                panel.clone(),
                                machine.clone(),
                                workspace.clone(),
                            );
                            row = row.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .mt(layout::SPACE_3)
                                    .text_size(TEXT)
                                    .line_height(relative(1.6))
                                    .child(md),
                            );
                        }
                        MessageSegment::Card(card) => {
                            row = row.child(self.render_ui_card(
                                thread.id,
                                *ix,
                                seg_ix,
                                card,
                                can_resume,
                                next_user_text,
                                machine.as_deref(),
                                workspace.as_ref(),
                                window.as_deref_mut(),
                                cx,
                            ));
                        }
                    }
                }
            }
        }
        // Show file cards and image previews ONLY for files/images actually
        // generated or written during this turn — never for existing workspace
        // files merely read or referenced in the reply.
        let remote = machine.is_some();
        let end_at = turn.end.and_then(|ix| match thread.items.get(ix) {
            Some(ChatItem::TurnEnd { at, .. }) => *at,
            _ => None,
        });
        let scope = TurnGenerationScope::from_turn(&thread.items, &turn.work, end_at, turn.ms, live);
        let mut deliverables = Vec::new();
        let mut gallery_images = Vec::new();
        for &ix in &turn.work {
            if let Some(item) = thread.items.get(ix) {
                collect_written_file_from_item(item, workspace.as_deref(), remote, &mut deliverables);
                gallery_images.extend(generated_images(item));
            }
        }
        let mut script_images: Vec<AttachmentItem> = Vec::new();
        if scope.has_mutating_tool {
            if !remote {
                let mut local_imgs = Vec::new();
                for &ix in &turn.visible {
                    if let Some(ChatItem::Assistant(text)) = thread.items.get(ix) {
                        let text = without_control_lines(text);
                        extract_generated_links(
                            &text,
                            workspace.as_deref(),
                            scope,
                            &mut local_imgs,
                            &mut deliverables,
                        );
                    }
                }
                local_imgs.retain(|p| !contains_file_path(&gallery_images, p, false));
                script_images.extend(local_imgs.into_iter().map(AttachmentItem::same));
            } else if let Some(ref device) = machine {
                let visible_texts: Vec<String> = turn
                    .visible
                    .iter()
                    .filter_map(|&ix| match thread.items.get(ix) {
                        Some(ChatItem::Assistant(text)) => Some(without_control_lines(text).into_owned()),
                        _ => None,
                    })
                    .collect();
                let refs: Vec<&str> = visible_texts.iter().map(String::as_str).collect();
                self.collect_remote_generated_files(
                    device,
                    workspace.as_deref(),
                    &refs,
                    scope,
                    &mut script_images,
                    &mut deliverables,
                    cx,
                );
                script_images.retain(|item| !contains_file_path(&gallery_images, &item.target, true));
            }
        }
        let card_key = turn.visible.last().copied().or_else(|| turn.work.last().copied()).unwrap_or(0);
        if !script_images.is_empty() {
            row = row.child(
                div().mt(layout::SPACE_3).child(render_attachment_items(
                    "turn-generated-image",
                    card_key,
                    &script_images,
                    false,
                    (360., 260.),
                    machine.clone(),
                    cx.entity().downgrade(),
                    &theme,
                )),
            );
        }
        if !deliverables.is_empty() {
            row = row.child(
                div().mt(layout::SPACE_3).child(render_file_cards(
                    "turn-file-card",
                    card_key,
                    &deliverables,
                    machine.clone(),
                    workspace.as_deref(),
                    cx.entity().downgrade(),
                    &theme,
                )),
            );
        }
        let automation_cards = extract_automation_setup_cards(&thread.items, &turn.work);
        for (card_ix, card) in automation_cards.iter().enumerate() {
            row = row.child(self.render_automation_setup_card(
                thread.id,
                card_key,
                card_ix,
                card,
                machine.clone(),
                can_resume,
                cx,
            ));
        }
        row
    }

    #[allow(clippy::too_many_arguments)]
    fn render_automation_setup_card(
        &self,
        thread_id: u64,
        turn_key: usize,
        card_ix: usize,
        card: &AutomationSetupCard,
        machine: Option<String>,
        can_resume: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let key = turn_key * 16 + card_ix;
        let machine_for_settings = machine.clone();
        let (icon, title, body, actions): (IconName, String, String, AnyElement) = match card {
            AutomationSetupCard::MacOsPermissions {
                missing_accessibility,
                missing_screen_recording,
            } => {
                let mut missing = Vec::new();
                if *missing_accessibility {
                    missing.push(t("Accessibility").to_string());
                }
                if *missing_screen_recording {
                    missing.push(t("Screen Recording").to_string());
                }
                let body = tf(
                    "Grant {permissions} in Settings → Automation so Codey can inspect and control desktop apps.",
                    &[("permissions", missing.join(" / "))],
                );
                let btns = div()
                    .pt_1()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(("chat-auto-settings", key))
                            .primary()
                            .app_label(t("Open Automation Settings"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(AgentPanelEvent::OpenAutomationSettings(
                                    machine_for_settings.clone(),
                                ));
                            })),
                    )
                    .when(can_resume, |row| {
                        row.child(
                            Button::new(("chat-auto-perm-continue", key))
                                .outline()
                                .app_label(t("Continue"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.resume_thread_after_card(
                                        thread_id,
                                        t("I've granted the required permissions. Please continue.").to_string(),
                                        cx,
                                    );
                                })),
                        )
                    });
                (
                    IconName::Monitor,
                    t("macOS Permissions Required").to_string(),
                    body,
                    btns.into_any_element(),
                )
            }
            AutomationSetupCard::ComputerUseDisabled => {
                let btns = div()
                    .pt_1()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(("chat-auto-cu-settings", key))
                            .primary()
                            .app_label(t("Open Automation Settings"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(AgentPanelEvent::OpenAutomationSettings(
                                    machine_for_settings.clone(),
                                ));
                            })),
                    )
                    .when(can_resume, |row| {
                        row.child(
                            Button::new(("chat-auto-cu-continue", key))
                                .outline()
                                .app_label(t("Continue"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.resume_thread_after_card(
                                        thread_id,
                                        t("I've enabled Computer Use. Please continue.").to_string(),
                                        cx,
                                    );
                                })),
                        )
                    });
                (
                    IconName::Monitor,
                    t("Computer Use is Off").to_string(),
                    t("Turn on Computer Use and grant macOS permissions in Settings → Automation so agents can operate apps on this Mac.")
                        .to_string(),
                    btns.into_any_element(),
                )
            }
            AutomationSetupCard::BrowserSetupRequired { extension_connected } => {
                let machine_enable = machine.clone();
                let mut btns = div().pt_1().flex().flex_wrap().items_center().gap_2();
                if *extension_connected {
                    btns = btns.child(
                        Button::new(("chat-auto-enable-browser", key))
                            .primary()
                            .app_label(t("Enable Browser Use"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let dev = machine_enable.clone();
                                cx.spawn(async move |this, cx| {
                                    let res = crate::agl_bridge::runtime()
                                        .spawn_blocking(move || {
                                            codey_core::device_cli::call(
                                                dev.as_deref(),
                                                "automation.config",
                                                serde_json::json!({ "browser_use_enabled": true }),
                                            )
                                        })
                                        .await;
                                    if matches!(res, Ok(Ok(_))) && can_resume {
                                        this.update(cx, |this, cx| {
                                            this.resume_thread_after_card(
                                                thread_id,
                                                t("I've enabled Browser Use. Please continue.").to_string(),
                                                cx,
                                            );
                                        })
                                        .ok();
                                    }
                                })
                                .detach();
                            })),
                    );
                }
                let settings_btn = Button::new(("chat-auto-browser-settings", key))
                    .app_label(t("Open Automation Settings"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(AgentPanelEvent::OpenAutomationSettings(
                            machine_for_settings.clone(),
                        ));
                    }));
                btns = btns.child(if *extension_connected {
                    settings_btn.outline()
                } else {
                    settings_btn.primary()
                });
                if !*extension_connected && can_resume {
                    btns = btns.child(
                        Button::new(("chat-auto-browser-continue", key))
                            .outline()
                            .app_label(t("Continue"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.resume_thread_after_card(
                                    thread_id,
                                    t("I've configured Browser Use. Please continue.").to_string(),
                                    cx,
                                );
                            })),
                    );
                }
                let (title, body) = if *extension_connected {
                    (
                        t("Browser Use is Off").to_string(),
                        t("The Codey Browser Extension is connected. Turn on Browser Use in Settings → Automation to let agents operate Chrome.")
                            .to_string(),
                    )
                } else {
                    (
                        t("Browser Setup Required").to_string(),
                        t("Install and connect the Codey Browser Extension (or enable Headless Browser) in Settings → Automation.")
                            .to_string(),
                    )
                };
                (IconName::Globe, title, body, btns.into_any_element())
            }
        };
        div()
            .id(("automation-setup-card", key))
            .mt(layout::SPACE_3)
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.35))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(icon).size(ICON).text_color(theme.primary))
                    .child(
                        div()
                            .text_size(TEXT)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(title),
                    ),
            )
            .child(
                div()
                    .text_size(TEXT)
                    .text_color(theme.muted_foreground)
                    .child(body),
            )
            .child(actions)
            .into_any_element()
    }

    pub(super) fn cached_remote_bot_workspace(&self, machine: &str, bot: &str) -> Option<PathBuf> {
        match self
            .remote_bot_workspaces
            .borrow()
            .get(&(machine.to_string(), bot.to_string()))
        {
            Some(RemoteLookup::Ready(dir)) => dir.clone(),
            _ => None,
        }
    }

    /// Return the cached default workspace for a remote bot, kicking off an
    /// async lookup via `agl_bridge` on first access.
    pub(super) fn resolve_remote_bot_workspace(
        &self,
        machine: &str,
        bot: &str,
        cx: &Context<Self>,
    ) -> Option<PathBuf> {
        let key = (machine.to_string(), bot.to_string());
        if let Some(entry) = self.remote_bot_workspaces.borrow().get(&key) {
            return match entry {
                RemoteLookup::Ready(dir) => dir.clone(),
                RemoteLookup::Pending => None,
            };
        }
        self.remote_bot_workspaces
            .borrow_mut()
            .insert(key.clone(), RemoteLookup::Pending);
        let machine_owned = machine.to_string();
        let bot_owned = bot.to_string();
        cx.spawn(async move |this, cx| {
            let result = agl_bridge::backend(Some(&machine_owned))
                .bot_workspace(&bot_owned)
                .await
                .ok();
            this.update(cx, |this, cx| {
                this.remote_bot_workspaces
                    .borrow_mut()
                    .insert(key, RemoteLookup::Ready(result));
                this.remote_probe_rev = this.remote_probe_rev.wrapping_add(1);
                cx.notify();
            })
            .ok();
        })
        .detach();
        None
    }

    /// Resolve message attachment paths for rendering: local paths (including
    /// pending uploads before sending) render directly; remote image paths that
    /// only exist on `machine` are fetched into the local preview cache so
    /// thumbnails display cleanly while clicks still target the remote file.
    pub(super) fn resolve_attachment_items(
        &self,
        paths: &[PathBuf],
        machine: Option<&str>,
        cx: &Context<Self>,
    ) -> Vec<AttachmentItem> {
        let mut items = Vec::with_capacity(paths.len());
        for path in paths {
            if let Some(device) = machine
                && is_image_path(path)
                && !path.is_file()
            {
                if let Some(cached) = self.resolve_remote_image_preview(device, path, cx) {
                    items.push(AttachmentItem {
                        display: cached,
                        target: path.clone(),
                    });
                } else {
                    items.push(AttachmentItem {
                        display: PathBuf::new(),
                        target: path.clone(),
                    });
                }
            } else {
                items.push(AttachmentItem::same(path.clone()));
            }
        }
        items
    }

    /// Resolve a remote image path into a locally cached temp file so chat
    /// bubbles can render remote generated images (such as QR codes) inline.
    pub(super) fn resolve_remote_image_preview(
        &self,
        machine: &str,
        remote_path: &std::path::Path,
        cx: &Context<Self>,
    ) -> Option<PathBuf> {
        let key = (machine.to_string(), remote_path.to_path_buf());
        if let Some(entry) = self.remote_image_previews.borrow().get(&key) {
            return match entry {
                RemoteLookup::Ready(local) => local.clone(),
                RemoteLookup::Pending => None,
            };
        }
        self.remote_image_previews
            .borrow_mut()
            .insert(key.clone(), RemoteLookup::Pending);
        let machine_owned = machine.to_string();
        let path_owned = remote_path.to_path_buf();
        cx.spawn(async move |this, cx| {
            let cached = cx
                .background_executor()
                .spawn(async move {
                    crate::surfaces::preview::fetch_remote_image_to_cache(&machine_owned, &path_owned)
                })
                .await;
            this.update(cx, |this, cx| {
                this.remote_image_previews
                    .borrow_mut()
                    .insert(key, RemoteLookup::Ready(cached));
                this.remote_probe_rev = this.remote_probe_rev.wrapping_add(1);
                cx.notify();
            })
            .ok();
        })
        .detach();
        None
    }

    /// Check linked files in a remote mutating turn against cached remote
    /// mtimes, spawning one batched background `stat` probe for uncached paths.
    /// Remote generated images are fetched to local cache for inline display;
    /// non-image files (and images still downloading) appear as file cards.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn collect_remote_generated_files(
        &self,
        machine: &str,
        workspace: Option<&std::path::Path>,
        texts: &[&str],
        scope: TurnGenerationScope,
        images_out: &mut Vec<AttachmentItem>,
        files_out: &mut Vec<PathBuf>,
        cx: &Context<Self>,
    ) {
        if !scope.has_mutating_tool || scope.window.is_none() {
            return;
        }
        let mut candidates = Vec::new();
        for text in texts {
            extract_remote_link_candidates(text, workspace, &mut candidates);
        }
        if candidates.is_empty() {
            return;
        }
        let mut to_probe = Vec::new();
        let mut confirmed_images = Vec::new();
        {
            let mut cache = self.remote_file_mtimes.borrow_mut();
            for path in candidates {
                if contains_file_path(files_out, &path, true)
                    || images_out.iter().any(|item| item.target == path)
                {
                    continue;
                }
                let key = (machine.to_string(), path.clone());
                match cache.get(&key) {
                    Some(RemoteLookup::Ready(Some(mtime))) => {
                        if scope.matches_mtime(*mtime) {
                            if is_image_path(&path) {
                                confirmed_images.push(path);
                            } else if is_deliverable_extension(&path) {
                                push_unique_file(files_out, path, true);
                            }
                        }
                    }
                    Some(RemoteLookup::Ready(None)) | Some(RemoteLookup::Pending) => {}
                    None => {
                        cache.insert(key, RemoteLookup::Pending);
                        to_probe.push(path);
                    }
                }
            }
        }
        for remote_img in confirmed_images {
            if let Some(local_cached) = self.resolve_remote_image_preview(machine, &remote_img, cx) {
                if !images_out.iter().any(|item| item.target == remote_img) {
                    images_out.push(AttachmentItem {
                        display: local_cached,
                        target: remote_img,
                    });
                }
            } else {
                // Keep a clickable card while the remote image downloads (or if too large).
                push_unique_file(files_out, remote_img, true);
            }
        }
        if to_probe.is_empty() {
            return;
        }
        let machine_owned = machine.to_string();
        cx.spawn(async move |this, cx| {
            let probed = cx
                .background_executor()
                .spawn({
                    let machine = machine_owned.clone();
                    let paths = to_probe.clone();
                    async move { probe_remote_mtimes(&machine, &paths) }
                })
                .await;
            this.update(cx, |this, cx| {
                {
                    let mut cache = this.remote_file_mtimes.borrow_mut();
                    for (path, mtime) in to_probe.into_iter().zip(probed) {
                        cache.insert((machine_owned.clone(), path), RemoteLookup::Ready(mtime));
                    }
                }
                this.remote_probe_rev = this.remote_probe_rev.wrapping_add(1);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The device and working folder for `thread_id`, handling project
    /// worktrees, remote threads, bot chats, and member threads.
    pub(super) fn thread_location(&self, thread_id: u64) -> (Option<String>, Option<PathBuf>) {
        let shared = self.s();
        let Some(thread) = shared.thread(thread_id) else {
            return (self.machine.clone(), self.project.clone());
        };
        let machine = thread.machine.clone();
        let dir = if let Some(chat_id) = thread.member_of {
            let chat = shared.thread(chat_id);
            match &thread.project {
                Some(project) => Some(
                    thread
                        .worktree
                        .as_ref()
                        .map_or_else(|| project.clone(), |w| w.dir_for(project)),
                ),
                None => chat.and_then(|c| {
                    if machine.is_none() {
                        c.chat_workspace()
                    } else {
                        c.group
                            .as_ref()
                            .and_then(|g| g.folder.clone())
                            .or_else(|| c.project.clone())
                            .or_else(|| {
                                let m = machine.as_deref()?;
                                let bot = c.bot.as_deref()?;
                                self.cached_remote_bot_workspace(m, bot)
                            })
                    }
                }),
            }
        } else if thread.group.is_some() {
            if machine.is_none() {
                thread.chat_workspace()
            } else {
                thread
                    .group
                    .as_ref()
                    .and_then(|g| g.folder.clone())
                    .or_else(|| thread.project.clone())
                    .or_else(|| {
                        let m = machine.as_deref()?;
                        let bot = thread.bot.as_deref()?;
                        self.cached_remote_bot_workspace(m, bot)
                    })
            }
        } else {
            thread
                .project
                .as_ref()
                .map(|project| {
                    thread
                        .worktree
                        .as_ref()
                        .map_or_else(|| project.clone(), |w| w.dir_for(project))
                })
                .or_else(|| (machine.is_none()).then(|| self.project.clone()).flatten())
        };
        (machine, dir)
    }

    pub(super) fn request_remote_thread(&self, id: u64, force_touch: bool) {
        let should_call = {
            let mut s = self.sm();
            let unloaded_members: Vec<u64> = if s.thread(id).is_some_and(|t| t.machine.is_some() && t.group.is_some()) {
                s.store
                    .threads
                    .iter()
                    .filter(|t| {
                        t.member_of == Some(id)
                            && s.remote.unloaded.contains_key(&t.id)
                            && !s.remote.loading.contains(&t.id)
                            && (force_touch || !s.remote.errors.contains_key(&t.id))
                    })
                    .map(|t| t.id)
                    .collect()
            } else {
                Vec::new()
            };
            if !unloaded_members.is_empty() {
                for member in unloaded_members {
                    s.remote.errors.remove(&member);
                    s.remote.loading.insert(member);
                }
                true
            } else if s.is_remote_unloaded(id) {
                if s.remote.loading.contains(&id) {
                    false
                } else if force_touch || !s.remote.errors.contains_key(&id) {
                    s.remote.errors.remove(&id);
                    s.remote.loading.insert(id);
                    true
                } else {
                    false
                }
            } else {
                force_touch && s.thread(id).is_some_and(|t| t.machine.is_some())
            }
        };
        if should_call {
            let _ = crate::desktop_core::client::action(crate::desktop_core::Action::LoadThread(id));
        }
    }

    pub(super) fn render_remote_loading(&self, id: u64, error: Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (icon, title, detail) = match error {
            Some(err) => (IconName::TriangleAlert, t("Could not load conversation").to_string(), Some(err)),
            None => (IconName::Loader, t("Loading…").to_string(), None),
        };
        let has_error = detail.is_some();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .pb(px(64.))
            .px_6()
            .gap(layout::SPACE_2)
            .bg(theme.background)
            .text_center()
            .child(Icon::new(icon).size(px(28.)).text_color(theme.muted_foreground))
            .child(div().text_size(rems(1.1)).font_weight(FontWeight::MEDIUM).child(title))
            .when_some(detail, |this, detail| {
                this.child(
                    div()
                        .max_w(px(420.))
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .child(detail),
                )
            })
            .when(has_error, |this| {
                this.child(
                    div().pt(layout::SPACE_2).child(
                        Button::new("retry-remote-load")
                            .primary()
                            .small()
                            .app_label(t("Retry"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.hub.update(cx, |hub, cx| hub.load_remote_thread(id, cx));
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    /// A new thread: one heading and the composer; the project and the rest
    /// are picked in the bar under it.
    /// The workspace's device, as it is reached now: a device reached
    /// another way (a direct link, the relay) goes by another id, and the
    /// workspace moves to it.
    pub(super) fn follow_workspace_device(&mut self) {
        let device = self
            .s()
            .store
            .workspaces
            .iter()
            .find(|w| Some(&w.id) == self.workspace.as_ref())
            .map(|w| w.device.clone());
        if let Some(device) = device
            && device != self.machine
        {
            self.machine = device;
        }
    }

    /// How the workspace's device can be reached, when it is another
    /// Codey device (what lives there shows only while it is connected).
    pub(super) fn device_reach(&self) -> Option<(String, crate::live::Reach)> {
        let machine = self.machine.clone().filter(|m| !crate::ssh::is_ssh(m) || crate::ssh::keeps_own(m))?;
        let reach = crate::desktop_core::client::reach(&machine);
        Some((machine, reach))
    }

    /// In place of the workspace's conversations while its device is not
    /// connected: nothing of it is kept here to show instead.
    pub(super) fn render_device_notice(&self, compact: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::live::Reach;
        let (machine, reach) = self.device_reach()?;
        let fallback = self
            .s()
            .store
            .workspaces
            .iter()
            .find(|w| Some(&w.id) == self.workspace.as_ref())
            .and_then(|w| w.device_name.clone());
        let name = self.machine_name(&machine, fallback.as_deref());
        let (icon, title, detail) = match reach {
            Reach::Connected => return None,
            Reach::Connecting => (IconName::Loader, tf("Connecting to {name}…", &[("name", name)]), None),
            Reach::Outdated => (
                IconName::TriangleAlert,
                tf("{name} needs a newer Codey", &[("name", name.clone())]),
                Some(tf("Update Codey on {name} to see its conversations here.", &[("name", name)])),
            ),
            Reach::Unavailable => (
                IconName::Monitor,
                tf("{name} is unavailable", &[("name", name)]),
                Some(t("Its conversations show here while it is online and connected.").to_string()),
            ),
        };
        let theme = cx.theme().clone();
        Some(
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .when(compact, |this| this.pt(px(48.)))
                .when(!compact, |this| this.justify_center().pb(px(64.)).bg(theme.background))
                .px_6()
                .gap(layout::SPACE_2)
                .text_center()
                .child(Icon::new(icon).size(if compact { px(20.) } else { px(28.) }).text_color(theme.muted_foreground))
                .child(
                    div()
                        .text_size(if compact { TEXT } else { rems(1.25) })
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .when_some(detail, |this, detail| {
                    this.child(div().text_size(TEXT).text_color(theme.muted_foreground).child(detail))
                })
                .into_any_element(),
        )
    }

    pub(super) fn render_empty(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.follow_workspace_device();
        if let Some(notice) = self.render_device_notice(false, cx) {
            return notice;
        }
        let theme = cx.theme().clone();
        use crate::motion::MotionExt as _;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px_6()
            .pb(px(64.))
            .bg(theme.background)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .text_size(rems(2.25))
                            .line_height(rems(2.75))
                            .font_weight(FontWeight::MEDIUM)
                            .text_center()
                            .child(t("What should we work on?")),
                    )
                    .child(
                        div()
                            .mt(px(28.))
                            .w_full()
                            .max_w(layout::NEW_CHAT_COMPOSER_MAX)
                            .child(self.composer_view.clone()),
                    )
                    .enter_slide_y("empty-chat-enter", crate::motion::tokens::SLIDE_CONTENT_Y),
            )
            .into_any_element()
    }

    pub(super) fn render_item(
        &self,
        thread_id: u64,
        ix: usize,
        item: &ChatItem,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let key = (thread_id, ix);
        let expanded = self.expanded.contains(&key);
        match item {
            ChatItem::User(message) => div()
                .group("user-message")
                .flex()
                .flex_col()
                .items_end()
                .gap(layout::SPACE_2)
                // Where a new session starts: the agent remembers none of what is above.
                .when(message.fresh, |this| {
                    this.child(
                        div()
                            .w_full()
                            .mb(layout::SPACE_2)
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_3)
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .child(div().flex_1().h(px(1.)).bg(theme.border))
                            .child(t("New session"))
                            .child(div().flex_1().h(px(1.)).bg(theme.border)),
                    )
                })
                // Sent by a scheduled task, which a click opens.
                .when_some(message.task.clone(), |this, task| {
                    let title = self.s().store.tasks.iter().find(|t| t.id == task).map(|t| t.title.clone());
                    this.child(
                        div()
                            .id(("user-task", ix))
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
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AgentPanelEvent::OpenTask(task.clone())))),
                    )
                })
                .when(!message.images.is_empty(), |this| {
                    let (machine, _) = self.thread_location(thread_id);
                    let resolved = self.resolve_attachment_items(&message.images, machine.as_deref(), cx);
                    this.child(render_attachment_items(
                        "user-image",
                        ix,
                        &resolved,
                        true,
                        (360., 260.),
                        machine,
                        cx.entity().downgrade(),
                        &theme,
                    ))
                })
                .when(!message.text.is_empty(), |this| {
                    this.child(
                        div()
                            .max_w(relative(0.82))
                            .px(layout::SPACE_4)
                            .py(layout::SPACE_3)
                            .rounded(layout::BUBBLE_RADIUS)
                            .bg(theme.secondary)
                            .text_size(TEXT)
                            .line_height(relative(1.6))
                            .child(gpui_kit::base::SelectableText::new(("user-message", ix), message.text.clone())),
                    )
                })
                // Copy and resend, shown while the pointer is over the message.
                .when(!message.text.is_empty() || !message.images.is_empty(), |this| {
                    let copied = self.copied == Some((thread_id, ix));
                    let text = message.text.clone();
                    let message = message.clone();
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_1)
                            .invisible()
                            .group_hover("user-message", |this| this.visible())
                            .when(!text.is_empty(), |this| {
                                this.child(
                                    Button::new(("copy-user-message", ix))
                                        .ghost()
                                        .small()
                                        .text_color(theme.muted_foreground)
                                        .app_icon(if copied { IconName::Check } else { IconName::Copy })
                                        .accessibility_label(t("Copy"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                            this.copied = Some((thread_id, ix));
                                            cx.notify();
                                        }))
                                        .app_tooltip(t("Copy")),
                                )
                            })
                            .child(
                                Button::new(("resend-user-message", ix))
                                    .ghost()
                                    .small()
                                    .text_color(theme.muted_foreground)
                                    .app_icon(IconName::RotateCcw)
                                    .accessibility_label(t("Resend"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let (machine, _) = this.thread_location(thread_id);
                                        this.attachments.clone_from(&message.images);
                                        this.remote_attachments.clear();
                                        if let Some(device) = machine {
                                            for path in &this.attachments {
                                                this.remote_attachments.insert(path.clone(), device.clone());
                                            }
                                        }
                                        this.composer.update(cx, |composer, cx| {
                                            composer.set_value(message.text.clone(), window, cx);
                                            composer.focus(window, cx);
                                        });
                                        cx.notify();
                                    }))
                                    .app_tooltip(t("Resend")),
                            ),
                    )
                })
                .into_any_element(),
            // Saved before errors like this were caught when the turn ended.
            ChatItem::Assistant(text) if crate::threads::provider_error(text).is_some() => {
                let message = crate::threads::provider_error(text).unwrap_or_default();
                self.render_item(thread_id, ix, &ChatItem::Error(message), false, cx)
            }
            ChatItem::Assistant(text) => {
                let text = without_control_lines(text);
                if text.trim().is_empty() {
                    return div().into_any_element();
                }
                let (machine, workspace) = self.thread_location(thread_id);
                let panel = cx.entity().downgrade();
                if let Some(card) = codey_core::turn_cards::extract_choice_card_from_text(&text) {
                    let (can_interact, next_user_text) = {
                        let s = self.s();
                        let is_busy = s.is_busy(thread_id);
                        let next_user = s.thread(thread_id).and_then(|t| {
                            t.items.get(ix + 1..).and_then(|rest| {
                                rest.iter().find_map(|item| match item {
                                    ChatItem::User(u) => Some(u.text.clone()),
                                    _ => None,
                                })
                            })
                        });
                        (!streaming && !is_busy && next_user.is_none(), next_user)
                    };
                    let mut col = div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(layout::SPACE_2)
                        .text_size(TEXT)
                        .line_height(relative(1.6));
                    if !card.prefix_markdown.is_empty() {
                        col = col.child(bind_markdown_links(
                            crate::style::markdown(("msg-pre", ix), card.prefix_markdown.clone(), cx).selectable(true),
                            panel.clone(),
                            machine.clone(),
                            workspace.clone(),
                        ));
                    }
                    col = col.child(self.render_choice_card(
                        thread_id,
                        ix,
                        &card,
                        can_interact,
                        next_user_text.as_deref(),
                        cx,
                    ));
                    if !card.suffix_markdown.is_empty() {
                        col = col.child(bind_markdown_links(
                            crate::style::markdown(("msg-post", ix), card.suffix_markdown.clone(), cx).selectable(true),
                            panel,
                            machine,
                            workspace,
                        ));
                    }
                    return col.into_any_element();
                }
                let md = bind_markdown_links(
                    crate::style::markdown(
                        ("msg", ix),
                        text.clone(),
                        cx,
                    )
                    .selectable(true),
                    panel,
                    machine,
                    workspace,
                );
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(TEXT)
                    .line_height(relative(1.6))
                    .child(md)
                    .into_any_element()
            }
            ChatItem::Thinking(text) => {
                let preview = thinking_preview(text, streaming);
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id(("thinking", ix))
                            .h(layout::CONTROL)
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_2)
                            .rounded_md()
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .cursor_pointer()
                            .hover(|this| this.text_color(theme.foreground))
                            .child(Icon::new(IconName::Brain).size(ICON).flex_none())
                            .child(div().flex_none().child(t("Thought")))
                            .when(!expanded, |this| {
                                this.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_color(theme.muted_foreground.opacity(0.7))
                                        .child(preview),
                                )
                            })
                            .when(streaming, |this| {
                                this.child(Spinner::new().with_size(crate::style::size::icon_pixels(cx)))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_expanded(key, cx))),
                    )
                    .when(expanded, |this| {
                        use crate::motion::MotionExt as _;
                        this.child(
                            div()
                                .ml(px(7.))
                                .my_1()
                                .pl(layout::SPACE_4)
                                .border_l_1()
                                .border_color(theme.border)
                                .text_size(TEXT)
                                .line_height(relative(1.55))
                                .text_color(theme.muted_foreground)
                                .child(text.clone())
                                .enter_panel(("thinking-body", ix)),
                        )
                    })
                    .into_any_element()
            }
            ChatItem::Tool {
                title,
                detail,
                path,
                output,
                status,
                code,
                images,
                ..
            } => {
                let running = *status == ToolStatus::Running;
                let shared = self.s();
                let on = shared.thread(thread_id);
                let machine = on.and_then(|t| t.machine.clone());
                let remote = machine.is_some();
                let member_root = on.and_then(|member| {
                    let chat = shared.thread(member.member_of?)?;
                    match &member.project {
                        Some(project) => Some(member.worktree.as_ref().map_or_else(|| project.clone(), |w| w.dir_for(project))),
                        None => chat.chat_workspace(),
                    }
                });
                let base = match on {
                    Some(t) if remote => t.project.as_deref(),
                    _ => member_root.as_deref().or(self.project.as_deref()),
                };
                let (canonical_title, canonical_detail) = canonical_tool(title, detail.as_deref());
                let (icon, text) = tool_line(canonical_title, canonical_detail, running, base);
                let code = code.as_ref().or_else(|| title.contains('\n').then_some(title));
                let has_output = output.as_ref().is_some_and(|o| !o.trim().is_empty())
                    || code.is_some()
                    || !images.is_empty();
                let inferred_path = path.clone().or_else(|| {
                    matches!(canonical_title, "Read" | "Edit" | "View image")
                        .then_some(canonical_detail)
                        .flatten()
                        .map(PathBuf::from)
                });
                let path = inferred_path.as_ref().map(|p| {
                    if p.is_absolute() {
                        p.clone()
                    } else if let Some(root) = base {
                        root.join(p)
                    } else {
                        p.clone()
                    }
                });
                let generated = canonical_title == "Generate image";
                let images = if generated { generated_images(item) } else { images.clone() };
                let shots = images.len();
                let tool_machine = machine.clone();
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id(("tool", ix))
                            .min_w_0()
                            .h(layout::CONTROL)
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_2)
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .when(has_output || path.is_some(), |this| {
                                this.cursor_pointer().hover(|this| this.text_color(theme.foreground))
                            })
                            .when(has_output, |this| {
                                this.on_click(cx.listener(move |this, _, _, cx| this.toggle_expanded(key, cx)))
                            })
                            .when(!has_output && path.is_some(), |this| {
                                let path = path.clone().unwrap();
                                let machine = tool_machine.clone();
                                this.on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(AgentPanelEvent::OpenFile {
                                        machine: machine.clone(),
                                        path: path.clone(),
                                    })
                                }))
                            })
                            .child(Icon::new(icon).size(ICON).flex_none())
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(text),
                            )
                            .when(shots > 0 && !expanded && !generated, |this| {
                                this.child(
                                    Icon::new(IconName::Image)
                                        .size(ICON)
                                        .flex_none()
                                        .text_color(theme.muted_foreground.opacity(0.7)),
                                )
                            })
                            .when(running, |this| this.child(Spinner::new().with_size(crate::style::size::icon_pixels(cx))))
                            .when(*status == ToolStatus::Failed, |this| {
                                // A command that exits non-zero is usually an
                                // agent looking around (`git status` outside a
                                // repo, a glob with no match): worth a note, not
                                // an alarm. Other tools failing is.
                                let command = canonical_title == "Run";
                                this.child(
                                    div()
                                        .flex_none()
                                        .text_size(TEXT)
                                        .text_color(if command { theme.muted_foreground } else { theme.danger })
                                        .child(if command { t("non-zero exit") } else { t("failed") }),
                                )
                            }),
                    )
                    .when(expanded && has_output, |this| {
                        use crate::motion::MotionExt as _;
                        this.child(
                            div()
                                .id(("tool-output", ix))
                                .my_1()
                                .max_h(px(260.))
                                .overflow_y_scroll()
                                .px_3()
                                .py_2()
                                .rounded(layout::RADIUS)
                                // Detail, not content: a faint panel, flush with the line above.
                                .bg(theme.secondary.opacity(0.45))
                                .border_1()
                                .border_color(theme.border.opacity(0.5))
                                .font_family(theme.mono_font_family.clone())
                                .text_size(TEXT)
                                .line_height(relative(1.5))
                                .text_color(theme.foreground.opacity(0.75))
                                .when_some(code.cloned(), |this, code| {
                                    this.child(div().text_color(theme.foreground).child(code))
                                        .when(output.is_some(), |this| {
                                            this.child(div().my_2().h(px(1.)).bg(theme.border))
                                        })
                                })
                                // Output ends with a newline; drawn as is, it leaves a blank line.
                                .child(output.as_deref().unwrap_or_default().trim_end().to_string())
                                .enter_panel(("tool-output-enter", ix)),
                        )
                    })
                    .when((expanded || generated) && !images.is_empty(), |this| {
                        let img_panel = cx.entity().downgrade();
                        let img_machine = machine.clone();
                        let resolved_images = self.resolve_attachment_items(&images, machine.as_deref(), cx);
                        this.child(
                            div()
                                .my_1()
                                .flex()
                                .flex_wrap()
                                .gap(layout::SPACE_2)
                                .children(resolved_images.into_iter().enumerate().map(|(n, item)| {
                                    let open_path = item.target.clone();
                                    let panel = img_panel.clone();
                                    let machine = img_machine.clone();
                                    let has_pixels = is_image_path(&item.display);
                                    let thumbnail = div()
                                        .id(("tool-image", ix * 64 + n))
                                        .max_w(px(360.))
                                        .rounded(layout::RADIUS)
                                        .overflow_hidden()
                                        .border_1()
                                        .border_color(theme.border)
                                        .cursor_pointer()
                                        .when(has_pixels, |el| {
                                            el.child(
                                                img(item.display.clone())
                                                    .max_w(px(360.))
                                                    .max_h(px(if generated { 360. } else { 220. })),
                                            )
                                        })
                                        .when(!has_pixels, |el| {
                                            el.h(px(32.))
                                                .px(px(10.))
                                                .bg(theme.secondary)
                                                .flex()
                                                .items_center()
                                                .child(file_label(&item.target, &theme))
                                        })
                                        .on_click(move |_, _, cx| {
                                            let _ = panel.update(cx, |_, cx| {
                                                cx.emit(AgentPanelEvent::OpenFile {
                                                    machine: machine.clone(),
                                                    path: open_path.clone(),
                                                });
                                            });
                                        });
                                    if has_pixels {
                                        thumbnail.context_menu(copy_image_menu(item.display)).into_any_element()
                                    } else {
                                        thumbnail.into_any_element()
                                    }
                                })),
                        )
                    })
                    .into_any_element()
            }
            ChatItem::TurnEnd { .. } => div().into_any_element(),
            ChatItem::Question {
                request_id,
                questions,
                answers,
                resolved_by,
            } => self.render_native_question_card(
                thread_id,
                ix,
                request_id,
                questions,
                answers.as_ref(),
                resolved_by.as_deref(),
                cx,
            ),
            ChatItem::Approval {
                request_id,
                title,
                detail,
                options,
                decision,
            } => match decision {
                Some(decision) => {
                    // Only a refusal is worth a line; an approval shows in the tool itself.
                    let (label, color) = match decision.as_str() {
                        "deny" => (t("Denied"), theme.danger),
                        _ => (t("Allowed"), theme.success),
                    };
                    div()
                        .h(layout::CONTROL)
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_2)
                        .text_size(TEXT)
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(IconName::ShieldCheck).size(ICON).text_color(color))
                        .child(div().flex_none().child(label))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(title.clone()),
                        )
                        .into_any_element()
                }
                None => {
                    let answer_button = |id: &'static str, label: &'static str, decision: &'static str, primary: bool| {
                        let request_id = request_id.clone();
                        div()
                            .id((id, ix))
                            .h(layout::CONTROL)
                            .px_3()
                            .flex()
                            .items_center()
                            .rounded(layout::RADIUS)
                            .text_size(TEXT)
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .map(|this| {
                                if primary {
                                    this.bg(theme.primary)
                                        .text_color(theme.primary_foreground)
                                        .hover(|this| this.bg(theme.primary_hover))
                                } else {
                                    this.bg(theme.secondary).hover(|this| this.bg(theme.secondary_hover))
                                }
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.answer(thread_id, request_id.clone(), decision, cx)
                            }))
                    };
                    let duplicate_detail = detail.as_deref().is_some_and(|d| d.trim() == title.trim());
                    let heading = if duplicate_detail {
                        t("Allow running this command?").to_string()
                    } else if title.ends_with('?') {
                        title.clone()
                    } else {
                        tf("Allow {title}?", &[("title", title.clone())])
                    };
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(layout::SPACE_2)
                        .p(layout::SPACE_3)
                        .rounded_xl()
                        .border_1()
                        .border_color(theme.warning.opacity(0.35))
                        .bg(theme.warning.opacity(0.06))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_start()
                                .gap(layout::SPACE_2)
                                .text_size(TEXT)
                                .font_weight(FontWeight::MEDIUM)
                                .child(
                                    Icon::new(IconName::ShieldQuestionMark)
                                        .size(ICON)
                                        .flex_none()
                                        .mt(px(2.))
                                        .text_color(theme.warning),
                                )
                                .child(div().flex_1().min_w_0().overflow_hidden().child(heading)),
                        )
                        .when_some(detail.clone(), |this, detail| {
                            this.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .px(layout::ROW_INSET)
                                    .py(px(6.))
                                    .rounded(layout::RADIUS)
                                    .bg(theme.secondary)
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(TEXT)
                                    .line_height(relative(1.5))
                                    .child(detail),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .gap(layout::SPACE_2)
                                .child(answer_button("approve", t("Allow"), "allow", true))
                                .when(options.iter().any(|o| o == "allow_session"), |this| {
                                    this.child(answer_button(
                                        "approve-session",
                                        t("Allow for session"),
                                        "allow_session",
                                        false,
                                    ))
                                })
                                .child(answer_button("deny", t("Deny"), "deny", false)),
                        )
                        .into_any_element()
                }
            },
            ChatItem::Plan(entries) => div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .px(layout::SPACE_4)
                .py(px(10.))
                .rounded_xl()
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .mb_1()
                        .flex()
                        .items_center()
                        .gap(layout::SPACE_2)
                        .text_size(TEXT)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(IconName::ListTodo).size(ICON))
                        .child(tf(
                            "Plan · {done}/{total}",
                            &[
                                ("done", entries.iter().filter(|e| e.status == "completed").count().to_string()),
                                ("total", entries.len().to_string()),
                            ],
                        )),
                )
                .children(entries.iter().map(|entry| {
                    let done = entry.status == "completed";
                    let active = entry.status == "in_progress";
                    div()
                        .flex()
                        .items_start()
                        .gap(layout::SPACE_2)
                        .text_size(TEXT)
                        .line_height(relative(1.5))
                        .child(
                            Icon::new(if done {
                                IconName::CircleCheck
                            } else if active {
                                IconName::CircleDot
                            } else {
                                IconName::Circle
                            })
                            .size(ICON)
                            .mt(px(3.))
                            .flex_none()
                            .text_color(if done {
                                theme.success
                            } else if active {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            }),
                        )
                        .child(
                            div()
                                .when(done, |this| this.line_through().text_color(theme.muted_foreground))
                                .child(entry.content.clone()),
                        )
                }))
                .into_any_element(),
            ChatItem::Handoff {
                from_agent,
                from_label,
                to_agent,
                to_label,
            } => {
                let line = || div().flex_1().h(px(1.)).bg(theme.border);
                div()
                    .my_2()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(line())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(layout::SPACE_2)
                            .text_size(TEXT)
                            .text_color(theme.muted_foreground)
                            .child(Icon::new(IconName::ArrowLeftRight).size(ICON))
                            .child(t(if from_agent == to_agent { "Model switch" } else { "Context handoff" }))
                            .child(div().w(px(2.)))
                            .child(agent_icon(from_agent, crate::style::size::icon_pixels(cx), cx))
                            .child(div().text_color(theme.foreground).child(from_label.clone()))
                            .child(Icon::new(IconName::ArrowRight).size(ICON))
                            .child(agent_icon(to_agent, crate::style::size::icon_pixels(cx), cx))
                            .child(
                                div()
                                    .text_color(agent_color(to_agent).unwrap_or(theme.foreground))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(to_label.clone()),
                            ),
                    )
                    .child(line())
                    .into_any_element()
            }
            ChatItem::Error(text) => div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(layout::SPACE_2)
                .px_3()
                .py(px(9.))
                .rounded(layout::RADIUS)
                .border_1()
                .border_color(theme.danger.opacity(0.25))
                .bg(theme.danger.opacity(0.08))
                .text_size(TEXT)
                .text_color(theme.danger)
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .gap(layout::SPACE_2)
                        .child(Icon::new(IconName::CircleAlert).size(ICON).mt(px(2.)).flex_none())
                        // Long errors wrap inside the box rather than run past it.
                        .child(div().flex_1().min_w_0().overflow_hidden().child(display_error(text))),
                )
                .child(
                    div()
                        .pl(px(24.))
                        .flex()
                        .items_center()
                        .child(
                            Button::new(("err-switch-model", ix))
                                .outline()
                                .small()
                                .text_color(theme.foreground)
                                .app_icon(IconName::ArrowLeftRight)
                                .app_label(t("Switch agent and model"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.request_model_picker(window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        }
    }

    /// Where the agent runs: this machine or another of the account's. A
    /// thread stays on the machine it started on.
    /// A setting of the composer's context bar that cannot change here.
    pub(super) fn context_label(
        &self,
        id: &'static str,
        icon: IconName,
        label: impl Into<SharedString>,
        _tooltip: Option<String>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        div()
            .id(id)
            .h(layout::CONTROL)
            .px_2()
            .flex()
            .items_center()
            .gap(layout::SPACE_2)
            .text_size(TEXT)
            .text_color(theme.muted_foreground)
            .child(Icon::new(icon).size(ICON))
            .child(label.into())
            .into_any_element()
    }

    /// A setting of the composer's context bar, as a menu button.
    pub(super) fn context_button(id: &'static str, icon: IconName, label: impl Into<SharedString>, cx: &App) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .h(layout::CONTROL)
            .app_icon(icon)
            .child(div().text_size(TEXT).child(label.into()))
            .text_size(TEXT)
            .text_color(cx.theme().muted_foreground)
            .dropdown_caret(true)
    }

}
