//! Bots in the agent panel: the Bots section of the sidebar, the dialogs
//! that make bots and group chats, and the bot/group chat view.

use std::{ops::Range, path::{Path, PathBuf}};

use gpui_kit::assets::IconName;
use gpui_kit::base::input::{Enter, Escape, MoveDown, MoveUp};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu},
    shimmer::ShimmerText,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::AgentPanel;
use crate::bot_dialog::{BotDialog, BotDialogEvent, GroupDialog, GroupDialogEvent};
use crate::bots::{self, Bot, GroupMessage};
use crate::i18n::{t, tf};
use crate::style::AppButtonStyle as _;
use crate::style::layout;
use crate::style::size::{ICON, TEXT};
use crate::threads::{ChatItem, Thread, ToolStatus, UserMessage, clock_time, display_title};

/// A row of the Bots section: a bot (and its conversations, the latest
/// first) or a group chat.
enum BotEntry {
    /// A bot, its chat (made when first opened), its latest preview line, and
    /// when that was last updated: one chat per bot.
    Bot(Box<Bot>, Option<u64>, Option<String>, u64),
    Group(u64, String, Vec<Bot>, Option<String>, u64),
}

type BotDialogAgents = (Option<Result<Vec<agl::protocol::AgentInfo>, String>>, Vec<(String, String)>);
type PopupMenuBuilder = Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

impl AgentPanel {
    // ---- Actions ------------------------------------------------------------

    /// Offered agents and favorites for a bot dialog on `machine`.
    fn bot_dialog_agents(
        &self,
        machine: Option<&str>,
        keep_agent: Option<&str>,
    ) -> BotDialogAgents {
        let s = self.s();
        let enabled = s.store.enabled_agents_for(machine);
        let key = machine.map(str::to_owned);
        let agents = s.agents_cache().get(&key).map(|result| {
            result.as_ref().map(|list| {
                list.iter()
                    .filter(|a| a.available && (enabled.contains(&a.id) || keep_agent == Some(a.id.as_str())))
                    .cloned()
                    .collect()
            }).map_err(Clone::clone)
        });
        let favorites = s
            .store
            .favorites
            .iter()
            .filter(|(a, _)| enabled.contains(a))
            .cloned()
            .collect();
        (agents, favorites)
    }

    pub(crate) fn refresh_bot_dialog_agents(&mut self, machine: Option<Option<&str>>, cx: &mut Context<Self>) {
        let Some(dialog) = self.bot_dialog.as_ref().map(|(d, _)| d.clone()) else {
            return;
        };
        let (dialog_machine, keep_agent) = {
            let d = dialog.read(cx);
            let m = d.machine().map(str::to_owned);
            let keep = (!d.selected_agent().is_empty()).then(|| d.selected_agent().to_owned());
            (m, keep)
        };
        if let Some(target) = machine
            && dialog_machine.as_deref() != target
        {
            return;
        }
        let (agents, favorites) = self.bot_dialog_agents(dialog_machine.as_deref(), keep_agent.as_deref());
        dialog.update(cx, |dialog, cx| dialog.set_agents(agents, favorites, cx));
    }

    /// Make a bot, or edit bot `id`.
    pub(crate) fn open_bot_dialog(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let (bot, machine) = match &id {
            Some(id) => {
                let s = self.s();
                let Some(mut bot) = s.store.bot(id).cloned() else { return };
                // Prefer the live private chat's agent/model/effort if present.
                if let Some(chat) = s.store.threads.iter().find(|t| {
                    t.machine == bot.device && t.is_bot_chat() && t.bot.as_deref() == Some(bot.id.as_str())
                }) && !chat.agent.is_empty()
                {
                    bot.agent = chat.agent.clone();
                    bot.model = chat.model.clone();
                    bot.effort = chat.effort.clone();
                }
                let machine = bot.device.clone();
                (Some(bot), machine)
            }
            None => {
                let machine = self
                    .s()
                    .store
                    .workspaces
                    .iter()
                    .find(|w| Some(&w.id) == self.workspace.as_ref())
                    .and_then(|w| w.device.clone());
                (None, machine)
            }
        };
        let keep_agent = bot.as_ref().filter(|b| !b.agent.is_empty()).map(|b| b.agent.as_str());
        let (agents, favorites) = self.bot_dialog_agents(machine.as_deref(), keep_agent);
        if agents.is_none() {
            let target = machine.clone();
            self.hub.update(cx, |hub, cx| hub.detect_agents(target, cx));
        }
        let default = if machine == self.agents_machine {
            (self.agent.clone(), self.model.clone(), self.effort.clone())
        } else {
            let s = self.s();
            (s.store.agent.clone(), s.store.model.clone(), s.store.effort.clone())
        };
        let editing = id.is_some();
        let dialog = cx.new(|cx| BotDialog::new(bot, machine, agents, favorites, default, window, cx));
        let subscription = cx.subscribe_in(&dialog, window, move |this: &mut Self, _, event, window, cx| {
            this.on_bot_dialog(id.as_deref(), event, window, cx)
        });
        self.bot_dialog = Some((dialog.clone(), subscription));
        let content = dialog.clone();
        window.open_dialog(cx, move |popup, _, _| {
            popup
                .w(px(crate::bot_dialog::BOT_WIDTH))
                .centered()
                .title(t(if editing { "Edit bot" } else { "Create new Bot" }))
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        window.defer(cx, move |window, cx| dialog.update(cx, |dialog, cx| dialog.focus(window, cx)));
    }

    fn on_bot_dialog(&mut self, id: Option<&str>, event: &BotDialogEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mut created = None;
        match event {
            BotDialogEvent::Save(profile) => {
                if let Some(id) = id {
                    if !self.hub.update(cx, |hub, cx| hub.edit_bot_profile(id, profile.clone(), cx)) {
                        return;
                    }
                    if let Some(agent) = profile.agent.as_deref().filter(|a| !a.is_empty()) {
                        self.picker.update(cx, |picker, cx| picker.ensure_models(agent, cx));
                    }
                } else {
                    let Some(id) = self.hub.update(cx, |hub, cx| {
                        hub.create_bot(
                            profile.clone(),
                            profile.agent.clone().or_else(|| self.agent.clone()),
                            "full".to_string(),
                            self.workspace.clone(),
                            cx,
                        )
                    }) else {
                        return;
                    };
                    created = Some(id);
                }
                self.set_sidebar_tab(super::SidebarTab::Bots, cx);
            }
            BotDialogEvent::ToggleFavorite { agent, model } => {
                let key = (agent.clone(), model.clone());
                if let Some(ix) = self.s().store.favorites.iter().position(|f| *f == key) {
                    self.sm().store.favorites.remove(ix);
                } else {
                    self.sm().store.favorites.push(key);
                }
                let favorites = self.s().store.favorites.clone();
                self.picker.update(cx, |picker, cx| picker.set_favorites(favorites.clone(), cx));
                if let Some((dialog, _)) = &self.bot_dialog {
                    dialog.update(cx, |dialog, cx| dialog.set_favorites(favorites, cx));
                }
                self.s().store.save();
                cx.notify();
                return;
            }
            BotDialogEvent::OpenAgentSettings(machine) => {
                window.close_dialog(cx);
                self.bot_dialog = None;
                cx.emit(super::AgentPanelEvent::OpenAgentSettings(machine.clone()));
                cx.notify();
                return;
            }
            BotDialogEvent::SignIn { machine, command } => {
                window.close_dialog(cx);
                self.bot_dialog = None;
                cx.emit(super::AgentPanelEvent::RunInTerminal {
                    machine: machine.clone(),
                    command: command.clone(),
                });
                cx.notify();
                return;
            }
            BotDialogEvent::Cancel => {}
        }
        window.close_dialog(cx);
        self.bot_dialog = None;
        if let Some(id) = created {
            self.open_bot(&id, window, cx);
        }
        cx.notify();
    }

    /// Start a group chat, or edit group chat `id`.
    pub(crate) fn open_group_dialog(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let group = match id {
            Some(id) => {
                let s = self.s();
                let Some(group) = s.thread(id).and_then(|t| s.store.group_of(t)) else { return };
                Some(group.clone())
            }
            None => None,
        };
        let all = self.workspace_bots();
        let editing = group.is_some();
        let dialog = cx.new(|cx| GroupDialog::new(all, group, window, cx));
        let subscription = cx.subscribe_in(&dialog, window, move |this: &mut Self, _, event: &GroupDialogEvent, window, cx| {
            this.on_group_dialog(id, event, window, cx)
        });
        self.group_dialog = Some((dialog.clone(), subscription));
        let content = dialog.clone();
        window.open_dialog(cx, move |popup, _, _| {
            popup
                .w(px(crate::bot_dialog::WIDTH))
                .centered()
                .title(t(if editing { "Edit group chat" } else { "New group chat" }))
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        window.defer(cx, move |window, cx| dialog.update(cx, |dialog, cx| dialog.focus(window, cx)));
    }

    fn on_group_dialog(&mut self, id: Option<u64>, event: &GroupDialogEvent, window: &mut Window, cx: &mut Context<Self>) {
        let chat = if let GroupDialogEvent::Save(group) = event {
            let (group, workspace) = ((**group).clone(), self.workspace.clone());
            let Some(chat) = self.hub.update(cx, |hub, cx| hub.save_group(group, workspace, cx)) else {
                return;
            };
            Some(chat)
        } else {
            None
        };
        window.close_dialog(cx);
        self.group_dialog = None;
        if let Some(chat) = chat.filter(|_| id.is_none()) {
            self.set_sidebar_tab(super::SidebarTab::Bots, cx);
            self.select_thread(chat, window, cx);
        } else if matches!(event, GroupDialogEvent::NewBot) {
            self.open_bot_dialog(None, window, cx);
        }
        cx.notify();
    }

    /// Show the private chat with `bot`.
    pub(crate) fn open_bot(&mut self, bot: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.hub.update(cx, |hub, cx| hub.bot_chat(bot, cx)) {
            self.select_thread(id, window, cx);
        }
    }

    pub(self) fn confirm_delete_bot(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.s().store.bot(&id).map(|b| b.name.clone()) else { return };
        let answer = window.prompt(
            PromptLevel::Warning,
            &tf("Delete the bot “{name}”?", &[("name", name)]),
            Some(t("This also deletes its conversations.")),
            &[PromptButton::ok(t("Delete")), PromptButton::cancel(t("Cancel"))],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.hub.update(cx, |hub, cx| hub.delete_bot(&id, cx))).ok();
            }
        })
        .detach();
    }

    pub(crate) fn open_im_channels_for_bot(
        &mut self,
        bot_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bot) = self.s().store.bot(&bot_id).cloned() else { return };
        let title = tf("IM Channels · {name}", &[("name", bot.name.clone())]);
        let dialog = cx.new(|cx| {
            crate::im_channel_dialog::ImChannelDialog::new(
                "bot".into(),
                bot.id.clone(),
                bot.name.clone(),
                bot.device.clone(),
                cx,
            )
        });
        window.open_dialog(cx, move |popup, _, _| {
            popup
                .w(px(crate::im_channel_dialog::WIDTH))
                .centered()
                .title(title.clone())
                .on_ok(|_, _, _| false)
                .child(dialog.clone())
        });
    }

    pub(crate) fn open_im_channels_for_group(
        &mut self,
        thread_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let info = {
            let s = self.s();
            s.thread(thread_id).and_then(|t| {
                let gid = t.group.as_ref()?.group.clone()?;
                let name = s
                    .store
                    .group(&gid)
                    .map(|g| g.name.clone())
                    .unwrap_or_else(|| t.title.clone());
                Some((gid, name, t.machine.clone()))
            })
        };
        let Some((gid, name, device)) = info else { return };
        let title = tf("IM Channels · {name}", &[("name", name.clone())]);
        let dialog = cx.new(|cx| {
            crate::im_channel_dialog::ImChannelDialog::new("group".into(), gid, name, device, cx)
        });
        window.open_dialog(cx, move |popup, _, _| {
            popup
                .w(px(crate::im_channel_dialog::WIDTH))
                .centered()
                .title(title.clone())
                .on_ok(|_, _, _| false)
                .child(dialog.clone())
        });
    }

    /// Local or remote Bots and Groups on `device` (`None` = this device) that
    /// an IM channel can bind to: `(kind, id, display_name)`.
    pub(crate) fn im_targets_on_device(&self, device: Option<&str>) -> Vec<(String, String, String)> {
        let s = self.s();
        let mut out: Vec<(String, String, String)> = s
            .store
            .bots
            .iter()
            .filter(|b| b.device.as_deref() == device)
            .map(|b| ("bot".to_string(), b.id.clone(), b.name.clone()))
            .collect();
        out.extend(
            s.store
                .groups
                .iter()
                .filter(|g| g.device.as_deref() == device)
                .map(|g| ("group".to_string(), g.id.clone(), g.name.clone())),
        );
        out
    }

    /// Send what is in the composer to group chat `id`.
    pub(crate) fn send_to_group(&mut self, id: u64, message: UserMessage, cx: &mut Context<Self>) -> bool {
        let sent = self.hub.update(cx, |hub, cx| hub.send_to_group(id, message, cx));
        if sent {
            self.group_follow = true;
            self.group_list.set_follow_mode(FollowMode::Tail);
        }
        sent
    }

}

/// One virtualized row in a bot or group chat transcript.
pub(super) enum GroupChatRow {
    Intro,
    Message {
        ix: usize,
        next_reply_ix: Option<usize>,
        divider: Option<String>,
        gap_px: f32,
        show_sender: bool,
    },
    Working {
        bot_id: String,
    },
    BottomSpacer,
}

mod chat;
mod helpers;
mod messages;
mod sidebar;
#[cfg(test)]
mod tests;

pub(super) use helpers::has_mention_query;
use helpers::{
    bot_sender_header, bot_sender_identity, last_chat_preview, live_bot_step_label,
    markdown_preview_text, mention_query, prepare_reply_bubbles, render_markdown_bubble,
    turn_bubbles, user_bubble_palette,
};
use sidebar::stacked_avatars;
