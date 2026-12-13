//! String-based service command routing kept compatible with older clients.

use super::*;

impl Engine {
    pub fn command(&mut self, method: &str, params: serde_json::Value, cx: &mut Cx<Self>) -> Result<serde_json::Value, String> {
        if method == "workspaces.add_project" {
            let path = std::path::Path::new(params["path"].as_str().ok_or("path is required")?);
            if !path.is_absolute() || !path.is_dir() {
                return Err(format!("{} is not a project directory on this device", path.display()));
            }
            let mut state = self.sm();
            let workspace = state.store.workspaces.iter_mut().find(|w| w.device.is_none()
                && params["workspace"].as_str().is_none_or(|id| id == w.id)).ok_or("workspace is gone")?;
            workspace.add_project(path);
            let result = serde_json::json!(workspace);
            state.store.save();
            drop(state);
            self.announce(HubEvent::WorkspacesChanged, cx);
            return Ok(result);
        }
        if method == "ssh.import" {
            let source = params["source"].as_str().filter(|s| !s.is_empty()).ok_or("source is required")?;
            let record: crate::ssh::migration::Record = serde_json::from_value(params["record"].clone()).map_err(|e| e.to_string())?;
            if let crate::ssh::migration::Record::Thread(t) = &record {
                let s = self.s();
                if t.is_bot_space() || s.thread(t.id).is_some_and(Thread::is_bot_space) {
                    return Err("bot chats belong to this device".into());
                }
                if s.is_busy(t.id) || s.has_running_task(t.id) {
                    return Err("a turn is still running in the destination thread".into());
                }
            }
            record.apply(source, &mut self.sm().store).map_err(|err| format!("{err:#}"))?;
            self.announce(HubEvent::WorkspacesChanged, cx);
            return Ok(serde_json::json!(true));
        }
        if method == "bots.create" {
            let profile: crate::desktop_core::BotProfile =
                serde_json::from_value(params["profile"].clone()).map_err(|e| e.to_string())?;
            let preferred_agent: Option<String> =
                serde_json::from_value(params["preferred_agent"].clone()).unwrap_or(None);
            let access = params["access"].as_str().unwrap_or("edit").to_string();
            let requested_workspace: Option<String> =
                serde_json::from_value(params["workspace"].clone()).unwrap_or(None);
            let (agent, model, effort, need_detect, workspace) = {
                let s = self.s();
                let workspace = requested_workspace.filter(|id| {
                    s.store.workspaces.iter().any(|w| w.device.is_none() && &w.id == id)
                });
                let cached = s.agents_cache().get(&None);
                let (agent, model, effort) = match profile.agent.filter(|a| !a.is_empty()) {
                    Some(agent) => (agent, profile.model.filter(|m| m != "default"), profile.effort),
                    None => {
                        let detected = cached.and_then(|result| result.as_deref().ok()).unwrap_or_default();
                        let agent = bots::available_agent(detected, &s.store.enabled_agents, preferred_agent.as_deref())
                            .map(|agent| agent.id.clone())
                            .unwrap_or_default();
                        (agent, None, None)
                    }
                };
                (agent, model, effort, cached.is_none(), workspace)
            };
            let avatar = if profile.avatar.trim().is_empty() {
                let (shape, color) = crate::bot_avatars::pick_default(self.s().store.bots.len());
                crate::bot_avatars::encode(shape.id, color.id)
            } else {
                profile.avatar
            };
            let bot = Bot {
                description: profile.description,
                instructions: profile.instructions.unwrap_or_default(),
                model,
                effort,
                workspace,
                ..Bot::new(profile.name, avatar, agent, access)
            };
            if self.s().store.bot(&bot.id).is_some() {
                return Err("bot ID is already in use".into());
            }
            let created = bot.clone();
            self.save_bot(bot, cx);
            if need_detect && created.agent.is_empty() {
                self.detect_agents(None, cx);
            }
            return Ok(serde_json::json!({ "bot": created }));
        }
        if method == "bots.edit_profile" {
            let id = params["id"].as_str().ok_or("id is required")?;
            crate::desktop_core::check_profile_id(id).map_err(|e| format!("{e:#}"))?;
            let profile: crate::desktop_core::BotProfile =
                serde_json::from_value(params["profile"].clone()).map_err(|e| e.to_string())?;
            let mut bot = self
                .s()
                .store
                .bot(id)
                .filter(|b| b.device.is_none())
                .cloned()
                .ok_or("bot is gone")?;
            bot.name = profile.name;
            if !profile.avatar.trim().is_empty() {
                bot.avatar = profile.avatar;
            }
            bot.description = profile.description;
            if let Some(instructions) = profile.instructions {
                bot.instructions = instructions;
            }
            let set_model = if let Some(agent) = profile.agent.filter(|a| !a.is_empty()) {
                bot.agent = agent;
                bot.model = profile.model.filter(|m| m != "default");
                bot.effort = profile.effort;
                true
            } else {
                false
            };
            let set_access = if let Some(access) = profile.access.filter(|a| !a.is_empty()) {
                bot.access = access;
                true
            } else {
                false
            };
            let updated = bot.clone();
            self.save_bot(bot, cx);
            if set_model {
                self.sync_bot_chat_model(&updated, cx);
            }
            if set_access {
                self.sync_bot_chat_access(&updated, cx);
            }
            return Ok(serde_json::json!({ "bot": updated }));
        }
        if method == "agents.args_get" {
            let agent = params["agent"].as_str().ok_or("agent is required")?;
            let args = self.s().store.agent_args.get(agent).cloned().unwrap_or_default();
            return Ok(serde_json::json!({ "args": args }));
        }
        if method == "agents.args_set" {
            let agent = params["agent"].as_str().ok_or("agent is required")?;
            let args: Vec<String> = serde_json::from_value(params["args"].clone()).unwrap_or_default();
            {
                let mut s = self.sm();
                if args.is_empty() {
                    s.store.agent_args.remove(agent);
                } else {
                    s.store.agent_args.insert(agent.to_string(), args);
                }
                s.store.save();
            }
            cx.notify();
            return Ok(serde_json::json!({ "ok": true }));
        }
        if method == "bots.delete" {
            let id = params["id"].as_str().ok_or("id is required")?;
            crate::desktop_core::check_profile_id(id).map_err(|e| format!("{e:#}"))?;
            if !self.s().store.bot(id).is_some_and(|b| b.device.is_none()) {
                return Err("bot is gone".into());
            }
            self.delete_bot(id, cx);
            return Ok(serde_json::json!({ "ok": true }));
        }
        if method == "bots.chat" {
            let id = params["id"].as_str().ok_or("id is required")?;
            crate::desktop_core::check_profile_id(id).map_err(|e| format!("{e:#}"))?;
            if !self.s().store.bot(id).is_some_and(|b| b.device.is_none()) {
                return Err("bot is gone".into());
            }
            let chat_id = self.bot_chat(id, cx).ok_or("bot is gone")?;
            let thread = self.s().thread(chat_id).map(Thread::meta_clone).ok_or("chat is gone")?;
            return Ok(serde_json::json!({ "id": chat_id, "thread": thread }));
        }
        if method == "bots.send" {
            let id = params["id"].as_u64().ok_or("id is required")?;
            let message: UserMessage =
                serde_json::from_value(params["message"].clone()).map_err(|e| e.to_string())?;
            if !self.s().thread(id).is_some_and(|t| t.machine.is_none() && t.group.is_some()) {
                return Err("this chat is no longer available on this device".into());
            }
            let turns = self.send_to_group(id, message, cx);
            let thread = self.s().thread(id).map(Thread::meta_clone);
            return Ok(serde_json::json!({ "turns": turns, "thread": thread }));
        }
        if method == "bots.stop" {
            let id = params["id"].as_u64().ok_or("id is required")?;
            if !self.s().thread(id).is_some_and(|t| t.machine.is_none() && t.group.is_some()) {
                return Err("this chat is no longer available on this device".into());
            }
            self.stop_group(id, cx);
            return Ok(serde_json::json!({ "ok": true }));
        }
        if method == "bots.peer_message" {
            let bot_id = params["bot_id"].as_str().ok_or("bot_id is required")?;
            crate::desktop_core::check_profile_id(bot_id).map_err(|e| format!("{e:#}"))?;
            let from_name = params["from_name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Teammate")
                .to_string();
            let query = params["query"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("query is required")?
                .to_string();
            let context = params["context"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let target_bot = self
                .s()
                .store
                .bot(bot_id)
                .filter(|b| b.device.is_none())
                .cloned()
                .ok_or("target bot is gone")?;
            let peer_sender = {
                let s = self.s();
                let matched = params["from_bot_id"]
                    .as_str()
                    .and_then(|id| s.store.bot(id))
                    .or_else(|| s.store.bots.iter().find(|b| b.name.eq_ignore_ascii_case(&from_name)));
                bots::PeerSender {
                    name: matched.map(|b| b.name.clone()).unwrap_or(from_name),
                    bot_id: matched.map(|b| b.id.clone()),
                    avatar: matched.map(|b| b.avatar.clone()),
                }
            };
            let chat_id = self.bot_chat(bot_id, cx).ok_or("target bot chat could not be opened")?;
            let full_text = match context {
                Some(ctx) => format!("{query}\n\nContext: {ctx}"),
                None => query,
            };
            {
                let mut s = self.sm();
                let thread = s.thread_mut(chat_id).ok_or("target chat is gone")?;
                thread
                    .group
                    .as_mut()
                    .ok_or("target chat has no group state")?
                    .messages
                    .push(bots::GroupMessage::from_peer(peer_sender, full_text));
                thread.updated_at = crate::threads::now_secs();
                if !s.is_shown(chat_id) {
                    s.unread.insert(chat_id);
                }
            }
            let turn_id = self
                .wake_member(chat_id, bot_id, true, false, cx)
                .ok_or("failed to wake target bot")?;
            let member_thread_id = self
                .s()
                .thread(chat_id)
                .and_then(|t| t.group.as_ref()?.topics.last().map(|topic| topic.thread))
                .ok_or("target bot topic thread missing")?;
            self.s().store.save();
            cx.emit(HubEvent::ThreadChanged(chat_id));
            cx.notify();
            return Ok(serde_json::json!({
                "chat_id": chat_id,
                "member_thread_id": member_thread_id,
                "turn_id": turn_id,
                "to_bot_id": target_bot.id,
                "to_name": target_bot.name,
                "to_avatar": target_bot.avatar,
            }));
        }
        if method == "bots.record_peer_exchange" {
            let source_thread = params["source_thread"]
                .as_u64()
                .ok_or("source_thread is required")?;
            let exchange: bots::PeerExchange =
                serde_json::from_value(params["exchange"].clone()).map_err(|e| e.to_string())?;
            let changed_chat = {
                let mut s = self.sm();
                let parent_chat = s.thread(source_thread).and_then(|t| t.member_of);
                let list = s.bot_runtime.active_peer_exchanges.entry(source_thread).or_default();
                if let Some(existing) = list.iter_mut().find(|e| e.id == exchange.id) {
                    *existing = exchange.clone();
                } else {
                    list.push(exchange.clone());
                }
                // Also patch an already-persisted message if the parent turn already closed.
                if let Some(chat_id) = parent_chat
                    && let Some(group) = s.thread_mut(chat_id).and_then(|t| t.group.as_mut())
                {
                    for msg in group.messages.iter_mut().rev() {
                        if let Some(existing) = msg.direct_messages.iter_mut().find(|e| e.id == exchange.id) {
                            *existing = exchange.clone();
                            s.store.save();
                            break;
                        }
                    }
                }
                parent_chat.unwrap_or(source_thread)
            };
            cx.emit(HubEvent::ThreadChanged(changed_chat));
            cx.notify();
            return Ok(serde_json::json!({ "ok": true }));
        }
        if method == "groups.save" {
            let mut group: bots::Group =
                serde_json::from_value(params["group"].clone()).map_err(|e| e.to_string())?;
            crate::desktop_core::check_profile_id(&group.id).map_err(|e| format!("{e:#}"))?;
            group.device = None;
            let requested_workspace: Option<String> =
                serde_json::from_value(params["workspace"].clone()).unwrap_or(None);
            let workspace = {
                let s = self.s();
                if !group.bots.iter().all(|id| s.store.bot(id).is_some_and(|b| b.device.is_none())) {
                    return Err("a bot in this group was removed".into());
                }
                requested_workspace.filter(|id| {
                    s.store.workspaces.iter().any(|w| w.device.is_none() && &w.id == id)
                })
            };
            let saved_group = group.clone();
            let chat_id = self.save_group(group, workspace, cx);
            let thread = self.s().thread(chat_id).map(Thread::meta_clone);
            return Ok(serde_json::json!({ "id": chat_id, "group": saved_group, "thread": thread }));
        }
        if method == "groups.current" {
            let tid = params["thread"].as_u64().ok_or("thread is required")?;
            let s = self.s();
            let chat_id = s
                .thread(tid)
                .and_then(|t| t.member_of.or(Some(t.id)))
                .ok_or("thread not found")?;
            let group = s
                .thread(chat_id)
                .filter(|t| t.is_group_chat())
                .and_then(|t| s.store.group_of(t))
                .cloned();
            return Ok(serde_json::json!({ "chat_id": chat_id, "group": group }));
        }
        if method == "threads.access" {
            let id = params["id"].as_u64().ok_or("id is required")?;
            let s = self.s();
            let thread = s.thread(id).ok_or("thread not found")?;
            if thread.machine.is_some() {
                return Err("that thread does not run on this device".into());
            }
            return Ok(serde_json::json!({ "access": thread.access }));
        }
        if method.starts_with("tasks.") {
            return self.task_command(method, params, cx);
        }
        let id = params["id"].as_u64().or_else(|| params["thread"]["id"].as_u64()).ok_or("id is required")?;
        if params["thread"]["id"].as_u64().is_some_and(|sent| sent != id) {
            return Err("thread ID mismatch".into());
        }
        let ours = |this: &Self| this.s().thread(id).is_some_and(|t| t.machine.is_none());
        let ok = serde_json::json!({ "ok": true });
        if method == "threads.prompt" {
            let message: UserMessage = serde_json::from_value(params["message"].clone()).map_err(|e| e.to_string())?;
            let turn_id = params["turn_id"].as_str().map(str::to_string).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            if self.s().thread(id).is_none() {
                let mut thread: Thread = serde_json::from_value(params["thread"].clone()).map_err(|e| e.to_string())?;
                if thread.is_bot_space() {
                    return Err("invalid remote thread".into());
                }
                thread.machine = None;
                thread.machine_name = None;
                thread.items.clear();
                thread.native_ids.clear();
                thread.session_epoch = None;
                thread.seen.clear();
                thread.context = None;
                let mut s = self.sm();
                if thread.workspace.as_ref().is_some_and(|w| !s.store.workspaces.iter().any(|ws| &ws.id == w && ws.device.is_none())) {
                    thread.workspace = None;
                }
                s.store.threads.insert(0, thread);
            } else if let Some(key) = params["thread"]["creation_key"].as_str()
                && self.s().thread(id).and_then(|t|t.creation_key.as_deref()) != Some(key) {
                return Err("thread ID is already in use".into());
            } else if !self.s().thread(id).is_some_and(|t| t.machine.is_none() && !t.is_bot_space()) {
                return Err("that thread does not run on this device".into());
            }
            let known = {
                let s = self.s();
                s.pending_prompts.get(&id).is_some_and(|q| q.iter().any(|p| p.turn_id == turn_id))
                    || s.remote.recent_ends.get(&id).is_some_and(|e| e.iter().any(|e| e.turn_id == turn_id))
            };
            // Sent again (an answer that got lost): queued once.
            if !known {
                let pending = PendingPrompt { turn_id: turn_id.clone(), message, state: PromptState::Waiting };
                self.sm().pending_prompts.entry(id).or_default().push_back(pending);
                self.dispatch_prompt(id, false, cx);
            }
            self.s().store.save();
            cx.emit(HubEvent::ThreadChanged(id));
            cx.notify();
            let live = self.s().live_of(id);
            return Ok(serde_json::json!({ "turn_id": turn_id, "live": live }));
        }
        if !ours(self) {
            return Err("that thread does not run on this device".into());
        }
        let text = |key: &str| params[key].as_str().map(str::to_string).ok_or(format!("{key} is required"));
        match method {
            "threads.dispatch" => self.dispatch_prompt(id, params["steer"].as_bool().unwrap_or(false), cx),
            "threads.unqueue" => self.remove_pending_prompt(id, &text("turn_id")?, cx),
            "threads.retry" => self.retry_pending_prompt(id, &text("turn_id")?, cx),
            "threads.stop" => self.stop(id, cx),
            "threads.answer" => self.answer(id, text("request_id")?, &text("decision")?, cx),
            "threads.answer_question" => {
                let answers = if params.get("answers").is_none_or(serde_json::Value::is_null) {
                    None
                } else {
                    Some(
                        serde_json::from_value::<HashMap<String, Vec<String>>>(params["answers"].clone())
                            .map_err(|e| format!("invalid answers: {e}"))?,
                    )
                };
                self.answer_question(id, text("request_id")?, answers, cx);
            }
            "threads.patch" => self.patch(id, &params, cx)?,
            other => return Err(format!("unknown method '{other}'")),
        }
        Ok(ok)
    }

}
