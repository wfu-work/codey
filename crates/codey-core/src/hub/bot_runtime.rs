//! Bot chats, group queues and member turn coordination.

use super::*;

impl Engine {
    // ---- Bots ---------------------------------------------------------------

    /// A bot created before local agent detection can run once an enabled
    /// agent becomes available. Saving its first default also updates chats
    /// that are still waiting for an agent.
    pub fn configure_pending_bots(&mut self, cx: &mut Cx<Self>) {
        let pending = {
            let s = self.s();
            let Some(Ok(agents)) = s.agents_cache().get(&None) else { return };
            let Some(agent) = bots::available_agent(agents, &s.store.enabled_agents, s.store.agent.as_deref()) else { return };
            s.store.bots.iter().filter(|bot| bot.device.is_none() && bot.agent.is_empty()).map(|bot| {
                Bot { agent: agent.id.clone(), ..bot.clone() }
            }).collect::<Vec<_>>()
        };
        for bot in pending {
            self.save_bot(bot, cx);
        }
    }

    /// Add a bot, or replace the one with its id. Its chats follow: the
    /// agent, model and access of the next turn, and the name.
    pub fn save_bot(&mut self, bot: Bot, cx: &mut Cx<Self>) {
        let mut s = self.sm();
        bots::write_profile(&bot);
        let previous = match s.store.bots.iter_mut().find(|b| b.id == bot.id) {
            Some(old) => Some(std::mem::replace(old, bot.clone())),
            None => {
                s.store.bots.insert(0, bot.clone());
                None
            }
        };
        let persona_changed = previous.as_ref().is_some_and(|old| bots::persona(old, "", bots::Setting::Private) != bots::persona(&bot, "", bots::Setting::Private));
        let folder_changed = previous.as_ref().is_some_and(|old| old.folder != bot.folder);
        let ids: Vec<u64> = s.store.threads.iter().filter(|t| t.machine.is_none() && t.bot.as_deref() == Some(&bot.id)).map(|t| t.id).collect();
        for id in ids {
            cx.emit(HubEvent::ThreadChanged(id));
            let busy = at_work(&s, id);
            let Some(thread) = s.thread_mut(id) else { continue };
            // Its chat is named after it, and its topics work in its folder.
            if thread.is_bot_chat() {
                thread.title = bot.name.clone();
                if let Some(group) = &mut thread.group {
                    group.folder = bot.folder.clone();
                }
                update_private_chat_defaults(thread, previous.as_ref(), &bot);
                continue;
            }
            let private = thread.member_of;
            if busy {
                continue;
            }
            // New instructions take a new session, which starts with them,
            // and a new folder one there; the agent resumes its conversation.
            let private_topic = private.and_then(|c| s.thread(c)).is_some_and(|t| t.is_bot_chat());
            let moved = folder_changed && private_topic;
            if (persona_changed || moved) && let Some(session) = s.sessions.remove(&id) {
                agl_bridge::backend(session.machine.as_deref()).close(session.id);
            }
            if private_topic {
                // Let the next turn compare this topic with its private chat
                // and reconfigure its existing named session when necessary.
                continue;
            }
            let Some(thread) = s.thread_mut(id) else { continue };
            set_bot_model(thread, &bot.agent, &bot.model);
            thread.effort = bot.effort.clone();
            thread.access = bot.access.clone();
        }
        // Its groups name it.
        let bots = s.store.bots.clone();
        for group in s.store.groups.iter().filter(|g| g.bots.contains(&bot.id)) {
            bots::write_group_profile(group, &bots);
        }
        s.store.save();
        drop(s);
        cx.notify();
    }

    /// Push a bot's explicitly saved agent/model/effort onto its local private
    /// chat thread(s), even if the chat previously diverged from the bot.
    pub fn sync_bot_chat_model(&mut self, bot: &Bot, cx: &mut Cx<Self>) {
        let mut s = self.sm();
        let mut changed = Vec::new();
        for thread in s
            .store
            .threads
            .iter_mut()
            .filter(|t| t.machine.is_none() && t.is_bot_chat() && t.bot.as_deref() == Some(&bot.id))
        {
            if thread.agent != bot.agent || thread.model != bot.model || thread.effort != bot.effort {
                set_bot_model(thread, &bot.agent, &bot.model);
                thread.effort.clone_from(&bot.effort);
                changed.push(thread.id);
            }
        }
        if !changed.is_empty() {
            s.store.save();
            drop(s);
            for id in changed {
                cx.emit(HubEvent::ThreadChanged(id));
            }
            cx.notify();
        }
    }

    /// Push a bot's explicitly saved access level onto its local private chat
    /// thread(s), even if the chat previously diverged from the bot.
    pub fn sync_bot_chat_access(&mut self, bot: &Bot, cx: &mut Cx<Self>) {
        let mut s = self.sm();
        let mut changed = Vec::new();
        for thread in s
            .store
            .threads
            .iter_mut()
            .filter(|t| t.machine.is_none() && t.is_bot_chat() && t.bot.as_deref() == Some(&bot.id))
        {
            if thread.access != bot.access {
                thread.access.clone_from(&bot.access);
                changed.push(thread.id);
            }
        }
        if !changed.is_empty() {
            s.store.save();
            drop(s);
            for id in changed {
                cx.emit(HubEvent::ThreadChanged(id));
            }
            cx.notify();
        }
    }

    /// Delete bot `id`, its private chats, and its place in group chats.
    pub fn delete_bot(&mut self, id: &str, cx: &mut Cx<Self>) {
        let threads: Vec<u64> = self
            .s()
            .store
            .threads
            .iter()
            .filter(|t| t.machine.is_none() && t.bot.as_deref() == Some(id))
            .map(|t| t.id)
            .collect();
        for thread in threads {
            self.remove_thread(thread, false, cx);
        }
        let mut s = self.sm();
        s.store.bots.retain(|b| !(b.device.is_none() && b.id == id));
        // Its memory, its chats' folders and their transcripts.
        let _ = std::fs::remove_dir_all(crate::paths::bot_dir(id));
        for thread in s.store.threads.iter_mut().filter(|t| t.machine.is_none()) {
            if let Some(group) = &mut thread.group {
                if group.bots.iter().any(|bot| bot == id) { cx.emit(HubEvent::ThreadChanged(thread.id)); }
                group.bots.retain(|b| b != id);
                group.members.remove(id);
                group.seen.remove(id);
            }
        }
        let bots: Vec<Bot> = s.store.bots.iter().filter(|b| b.device.is_none()).cloned().collect();
        for group in s.store.groups.iter_mut().filter(|g| g.device.is_none() && g.bots.iter().any(|b| b == id)) {
            group.bots.retain(|b| b != id);
            bots::write_group_profile(group, &bots);
        }
        // Its own routines, and the tasks that talk to it, go with it.
        s.store.tasks.retain(|task| {
            task.device.is_some()
                || (task.target != Target::Bot(id.to_string()) && task.owner != tasks::Owner::Bot(id.to_string()))
        });
        s.store.save();
        drop(s);
        self.announce(HubEvent::TasksChanged, cx);
        cx.notify();
    }

    /// The private chat with `bot`: a bot has one, made the first time.
    pub fn bot_chat(&mut self, bot: &str, cx: &mut Cx<Self>) -> Option<u64> {
        let existing = self
            .s()
            .store
            .threads
            .iter()
            .filter(|t| t.machine.is_none() && t.is_bot_chat() && t.group.is_some() && t.bot.as_deref() == Some(bot))
            .max_by_key(|t| (!t.settled, t.updated_at, t.id))
            .map(|t| t.id);
        if let Some(id) = existing {
            let seeded = {
                let mut s = self.sm();
                let bot = s.store.bot(bot).filter(|b| b.device.is_none()).cloned();
                let seeded = bot
                    .as_ref()
                    .and_then(|bot| s.thread_mut(id).map(|thread| ensure_bot_greeting(thread, bot)))
                    .unwrap_or(false);
                if seeded {
                    s.store.save();
                }
                seeded
            };
            if seeded {
                cx.emit(HubEvent::ThreadChanged(id));
                cx.notify();
            }
            return Some(id);
        }
        let mut s = self.sm();
        let bot = s.store.bot(bot).filter(|b| b.device.is_none())?.clone();
        let mut thread = bot_chat_thread(&bot);
        ensure_bot_greeting(&mut thread, &bot);
        // In the bot's workspace, as its chats belong there.
        thread.workspace = s.store.bot_workspace(&bot).map(|w| w.id.clone());
        let id = thread.id;
        s.store.threads.insert(0, thread);
        s.store.save();
        drop(s);
        cx.emit(HubEvent::ThreadChanged(id));
        cx.notify();
        Some(id)
    }

    /// Mirror a bot returned from a remote RPC right away, without waiting for
    /// the next poll round.
    pub fn apply_remote_bot(&mut self, machine: String, mut bot: Bot, cx: &mut Cx<Self>) {
        bot.device = Some(machine.clone());
        let mut s = self.sm();
        let previous = match s
            .store
            .bots
            .iter_mut()
            .find(|b| b.id == bot.id && b.device.as_deref() == Some(machine.as_str()))
        {
            Some(existing) => Some(std::mem::replace(existing, bot.clone())),
            None => {
                s.store.bots.insert(0, bot.clone());
                None
            }
        };
        let model_changed = previous
            .as_ref()
            .is_some_and(|old| old.agent != bot.agent || old.model != bot.model || old.effort != bot.effort);
        let access_changed = previous.as_ref().is_some_and(|old| old.access != bot.access);
        let mut changed_threads = Vec::new();
        for thread in s.store.threads.iter_mut().filter(|t| {
            t.machine.as_deref() == Some(machine.as_str())
                && t.is_bot_chat()
                && t.bot.as_deref() == Some(&bot.id)
        }) {
            thread.title = bot.name.clone();
            if model_changed && !bot.agent.is_empty() {
                set_bot_model(thread, &bot.agent, &bot.model);
                thread.effort.clone_from(&bot.effort);
            }
            if access_changed && !bot.access.is_empty() {
                thread.access.clone_from(&bot.access);
            }
            changed_threads.push(thread.id);
        }
        drop(s);
        for id in changed_threads {
            cx.emit(HubEvent::ThreadChanged(id));
        }
        cx.notify();
    }

    /// Drop a remote bot and its mirrored threads immediately after deletion.
    pub fn apply_remote_bot_deleted(&mut self, machine: &str, id: &str, cx: &mut Cx<Self>) {
        let threads: Vec<u64> = self
            .s()
            .store
            .threads
            .iter()
            .filter(|t| t.machine.as_deref() == Some(machine) && t.bot.as_deref() == Some(id))
            .map(|t| t.id)
            .collect();
        for thread in threads {
            live::forget(machine, thread);
            self.remove_thread(thread, false, cx);
        }
        let mut s = self.sm();
        s.store.bots.retain(|b| !(b.id == id && b.device.as_deref() == Some(machine)));
        let mut changed_groups = Vec::new();
        for thread in s.store.threads.iter_mut().filter(|t| t.machine.as_deref() == Some(machine)) {
            if let Some(group) = &mut thread.group {
                if group.bots.iter().any(|b| b == id) {
                    changed_groups.push(thread.id);
                }
                group.bots.retain(|b| b != id);
                group.members.remove(id);
                group.seen.remove(id);
            }
        }
        for group in s.store.groups.iter_mut().filter(|g| g.device.as_deref() == Some(machine)) {
            group.bots.retain(|b| b != id);
        }
        drop(s);
        for tid in changed_groups {
            cx.emit(HubEvent::ThreadChanged(tid));
        }
        cx.notify();
    }

    /// Mirror a bot/group chat thread returned from a remote RPC right away.
    pub fn apply_remote_bot_thread(&mut self, machine: String, mut thread: Thread, cx: &mut Cx<Self>) {
        let id = thread.id;
        let mut s = self.sm();
        let name = s.machine_name(&machine, None);
        thread.machine = Some(machine.clone());
        thread.machine_name = Some(name);
        match s.thread_mut(id) {
            Some(existing) if existing.machine.as_deref() == Some(machine.as_str()) => {
                thread.items = std::mem::take(&mut existing.items);
                *existing = thread;
            }
            Some(_) => return,
            None => s.store.threads.insert(0, thread),
        }
        if let Some(t) = s.thread(id) {
            live::applied(&machine, t);
        }
        s.store.ensure_workspaces(&remote::this_name());
        drop(s);
        cx.emit(HubEvent::ThreadChanged(id));
        cx.notify();
    }

    /// Mirror a remote group and its chat thread returned from `groups.save`.
    pub fn apply_remote_group(&mut self, machine: String, mut group: bots::Group, thread: Option<Thread>, cx: &mut Cx<Self>) {
        group.device = Some(machine.clone());
        {
            let mut s = self.sm();
            match s
                .store
                .groups
                .iter_mut()
                .find(|g| g.id == group.id && g.device.as_deref() == Some(machine.as_str()))
            {
                Some(existing) => *existing = group,
                None => s.store.groups.insert(0, group),
            }
        }
        if let Some(thread) = thread {
            self.apply_remote_bot_thread(machine, thread, cx);
        } else {
            cx.notify();
        }
    }

    /// Add a group, or change the one with its id, and keep its chat in
    /// step: named after it, with its bots, working in its folder. A bot
    /// taken out leaves its work behind; one still in starts a new session
    /// (resuming its conversation) when the rules or folder changed. The id
    /// of its chat, made for a new group in `workspace`.
    pub fn save_group(&mut self, group: bots::Group, workspace: Option<String>, cx: &mut Cx<Self>) -> u64 {
        let (chat, gone) = {
            let mut s = self.sm();
            let old = s.store.groups.iter().find(|g| g.device.is_none() && g.id == group.id).cloned();
            match s.store.groups.iter_mut().find(|g| g.device.is_none() && g.id == group.id) {
                Some(slot) => *slot = group.clone(),
                None => s.store.groups.insert(0, group.clone()),
            }
            let members: Vec<Bot> = group
                .bots
                .iter()
                .filter_map(|b| s.store.bot(b).filter(|bot| bot.device.is_none()).cloned())
                .collect();
            bots::write_group_profile(&group, &members);
            let existing = s
                .store
                .threads
                .iter()
                .find(|t| {
                    t.machine.is_none()
                        && t.is_group_chat()
                        && t.group.as_ref().and_then(|c| c.group.as_deref()) == Some(group.id.as_str())
                })
                .map(|t| t.id);
            match existing {
                None => {
                    let mut thread = Thread::new(None, String::new(), s.store.access.clone());
                    thread.title = group.name.clone();
                    thread.workspace = workspace;
                    thread.group = Some(bots::Chat {
                        group: Some(group.id.clone()),
                        bots: group.bots.clone(),
                        folder: group.folder.clone(),
                        ..Default::default()
                    });
                    let id = thread.id;
                    s.store.threads.insert(0, thread);
                    (id, Vec::new())
                }
                Some(id) => {
                    let thread = s.thread_mut(id).expect("the chat is there");
                    thread.title = group.name.clone();
                    let chat = thread.group.as_mut().expect("a chat");
                    let gone: Vec<u64> = chat.members.iter().filter(|(bot, _)| !group.bots.contains(bot)).map(|(_, m)| *m).collect();
                    chat.members.retain(|bot, _| group.bots.contains(bot));
                    chat.seen.retain(|bot, _| group.bots.contains(bot));
                    chat.bots = group.bots.clone();
                    chat.folder = group.folder.clone();
                    let renewed = old.is_some_and(|old| old.folder != group.folder || old.rules != group.rules);
                    if renewed {
                        let idle: Vec<u64> =
                            s.store.threads.iter().filter(|t| t.member_of == Some(id)).map(|t| t.id).filter(|m| !at_work(&s, *m)).collect();
                        for member in idle {
                            if let Some(session) = s.sessions.remove(&member) {
                                agl_bridge::backend(session.machine.as_deref()).close(session.id);
                            }
                        }
                    }
                    (id, gone)
                }
            }
        };
        for member in gone {
            self.remove_thread(member, false, cx);
        }
        self.s().store.save();
        cx.emit(HubEvent::ThreadChanged(chat));
        cx.notify();
        chat
    }

    /// The user (or a scheduled task, for them) writes in chat `id`: a bot's
    /// chat has its bot answer; a group's is routed by `agc-core` (deterministic
    /// `@mention`/`@all`/bare-name fast-path, else elected healthy Acting Leader
    /// with single-shot `<agc-plan>` semantic scheduling and automatic failover).
    pub fn send_to_group(&mut self, id: u64, message: UserMessage, cx: &mut Cx<Self>) -> Vec<String> {
        let (targets, dispatch_order) = {
            let mut s = self.sm();
            let Some(thread) = s.thread(id) else { return Vec::new() };
            let Some(group) = &thread.group else { return Vec::new() };
            let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
            let (targets, dispatch_order): (Vec<agc_core::RouteTarget>, bots::DispatchOrder) = if thread.bot.is_some() {
                // A private chat: the bot answers whatever is said.
                (
                    group
                        .bots
                        .iter()
                        .map(|b| agc_core::RouteTarget {
                            member_id: b.clone(),
                            addressed: true,
                            can_plan: false,
                            reason: agc_core::RouteReason::PrivateChat,
                        })
                        .collect(),
                    bots::DispatchOrder::Sequential,
                )
            } else {
                let group_def = group.group.as_deref().and_then(|gid| s.store.group(gid));
                let hops = s.bot_runtime.group_hops.get(&id).copied().unwrap_or(bots::MAX_BOT_HOPS);
                let agc_room = bots::build_agc_room(
                    &thread.title,
                    group_def,
                    group,
                    &members,
                    hops,
                    thread.chat_workspace(),
                    &s.bot_runtime.bot_health,
                );
                let agc_msg = agc_core::RoomMessage::user(message.text.clone())
                    .with_attachments(message.images.clone());
                let decision = agc_core::Router::route_user_message(&agc_room, &agc_msg);
                (decision.targets, decision.dispatch_order)
            };
            let thread = s.thread_mut(id).expect("the thread is there");
            crate::im_bridge::note_user_message(id, message.im_source.as_ref());
            let mut said = GroupMessage::user(message.text, message.images);
            said.task = message.task;
            said.im_source = message.im_source;
            let chat = thread.group.as_mut().expect("a group");
            chat.messages.push(said);
            chat.last_question_by = None;
            thread.updated_at = crate::threads::now_secs();
            s.bot_runtime.group_hops.insert(id, bots::MAX_BOT_HOPS);
            s.bot_runtime.group_planning_tried.remove(&id);
            (targets, dispatch_order)
        };
        let turns = self.dispatch_group_targets(id, targets, dispatch_order, true, cx);
        if turns.is_empty() {
            self.s().store.save();
        }
        cx.emit(HubEvent::ThreadChanged(id));
        cx.notify();
        turns
    }

    pub fn has_queued_group_members(&self, id: u64) -> bool {
        self.s().bot_runtime.group_queue.get(&id).is_some_and(|q| !q.is_empty())
    }

    /// Dispatch a set of [`agc_core::RouteTarget`]s either sequentially (via `group_queue`)
    /// or concurrently (`DispatchOrder::Parallel`).
    pub fn dispatch_group_targets(
        &mut self,
        id: u64,
        targets: Vec<agc_core::RouteTarget>,
        dispatch_order: bots::DispatchOrder,
        replace_queue: bool,
        cx: &mut Cx<Self>,
    ) -> Vec<String> {
        if dispatch_order == bots::DispatchOrder::Parallel {
            if replace_queue {
                self.sm().bot_runtime.group_queue.remove(&id);
            }
            return targets
                .into_iter()
                .filter_map(|t| self.wake_member(id, &t.member_id, t.addressed, t.can_plan, cx))
                .collect();
        }
        if targets.len() <= 1 && replace_queue {
            self.sm().bot_runtime.group_queue.remove(&id);
            return targets
                .into_iter()
                .filter_map(|t| self.wake_member(id, &t.member_id, t.addressed, t.can_plan, cx))
                .collect();
        }
        {
            let mut s = self.sm();
            let queue = s.bot_runtime.group_queue.entry(id).or_default();
            if replace_queue {
                queue.clear();
                for target in targets {
                    if !queue.iter().any(|q| q.member_id == target.member_id) {
                        queue.push_back(target);
                    }
                }
            } else {
                for target in targets.into_iter().rev() {
                    queue.retain(|q| q.member_id != target.member_id);
                    queue.push_front(target);
                }
            }
        }
        self.advance_group_queue(id, cx).into_iter().collect()
    }

    /// Wake the next queued member in a sequential group chat, skipping any
    /// entry that has nothing new to read.
    pub fn advance_group_queue(&mut self, id: u64, cx: &mut Cx<Self>) -> Option<String> {
        loop {
            let next = {
                let mut s = self.sm();
                let popped = s.bot_runtime.group_queue.get_mut(&id).and_then(VecDeque::pop_front);
                if s.bot_runtime.group_queue.get(&id).is_some_and(VecDeque::is_empty) {
                    s.bot_runtime.group_queue.remove(&id);
                }
                popped
            };
            let target = next?;
            if let Some(turn_id) = self.wake_member(id, &target.member_id, target.addressed, target.can_plan, cx) {
                return Some(turn_id);
            }
        }
    }

    /// Give `bot` the messages of group `id` it has not seen, in its member
    /// thread (made on first use), for it to answer; the turn asked of it.
    pub fn wake_member(&mut self, id: u64, bot: &str, mentioned: bool, can_plan: bool, cx: &mut Cx<Self>) -> Option<String> {
        let (member, message) = {
            let mut s = self.sm();
            let me = s.store.bot(bot).cloned()?;
            let thread = s.thread(id)?;
            let group = thread.group.clone()?;
            let title = thread.title.clone();
            let workspace = thread.workspace.clone();
            let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
            let refs: Vec<&Bot> = members.iter().collect();
            let from = group.seen.get(bot).copied().unwrap_or(0).min(group.messages.len());
            let new = &group.messages[from..];
            // Its own words it knows; nothing new, nothing to answer.
            if !new.iter().any(|m| m.from.as_deref() != Some(bot)) {
                return None;
            }
            let images: Vec<std::path::PathBuf> = new.iter().flat_map(|m| m.images.clone()).collect();
            if thread.bot.is_some() {
                let (member, text) = next_topic(&mut s, id, &me, from);
                (member, UserMessage { text, images, ..Default::default() })
            } else {
                let shared = thread.chat_workspace().unwrap_or_else(|| crate::paths::thread_dir(id));
                // Its thread here, unless that has grown large or gone cold:
                // then a fresh one, which goes on from the group's last messages.
                let current = group.members.get(bot).copied().filter(|m| s.thread(*m).is_some());
                let current = current.filter(|m| at_work(&s, *m) || !worn(&s, *m));
                let earlier = if current.is_none() { &group.messages[..from] } else { &[][..] };
                let group_def = group.group.as_deref().and_then(|gid| s.store.group(gid));
                let text = bots::group_prompt_with_agc(
                    &title,
                    group_def,
                    &me,
                    &refs,
                    earlier,
                    new,
                    mentioned,
                    can_plan,
                    &s.bot_runtime.bot_health,
                    &shared,
                );
                let member = match current {
                    Some(member) => member,
                    None => {
                        let mut thread = bot_thread(&me, format!("{} · {}", me.name, title));
                        // In a group, the group's folder, not the bot's own.
                        thread.project = None;
                        thread.member_of = Some(id);
                        thread.workspace = workspace;
                        let member = thread.id;
                        s.store.threads.push(thread);
                        member
                    }
                };
                let thread = s.thread_mut(id).expect("the group is there");
                let group = thread.group.as_mut().expect("a group");
                group.members.insert(bot.to_string(), member);
                group.seen.insert(bot.to_string(), group.messages.len());
                s.bot_runtime.group_turn_can_plan.insert(member, can_plan);
                s.bot_runtime.group_seen_backup.insert(member, from);
                (member, UserMessage { text, images, ..Default::default() })
            }
        };
        Some(self.enqueue(member, message, cx))
    }

    /// A bot's thread `id` finished a turn: what it asked to remember goes
    /// to its memory, or in a group chat to the group's (and out of the
    /// answer either way).
    pub fn bot_turn_ended(&mut self, id: u64, work_start: Option<usize>) {
        let mut s = self.sm();
        let Some(thread) = s.thread(id) else { return };
        let Some(bot) = thread.bot.clone() else { return };
        let chat = thread.member_of;
        let group_chat = chat.and_then(|c| s.thread(c)).filter(|t| t.is_group_chat());
        let group = group_chat.and_then(|t| t.group.as_ref()?.group.clone());
        let Some(thread) = s.thread_mut(id) else { return };
        let start = work_start.unwrap_or_else(|| thread.items.iter().rposition(|i| matches!(i, ChatItem::User(_))).map_or(0, |ix| ix + 1));
        let (mut shared, mut mine) = (Vec::new(), Vec::new());
        for item in &mut thread.items[start..] {
            if let ChatItem::Assistant(text) = item {
                let (shown, notes, personal) = bots::take_scoped_memories(text);
                if !notes.is_empty() || !personal.is_empty() {
                    *text = shown;
                    shared.extend(notes);
                    mine.extend(personal);
                }
                let (shown, asked) = bots::take_new_topic(text);
                if asked {
                    *text = shown;
                }
            }
        }
        match group {
            Some(group) => bots::remember_at(&bots::group_memory_path(&group), &shared),
            None => mine.append(&mut shared),
        }
        bots::remember(&bot, &mine);
        s.store.save();
    }

    /// Member thread `id` finished a turn: handle silent `<agc-plan>` directives,
    /// health tracking & leader failover, attach any private peer exchanges, post replies,
    /// or advance the turn queue on `[PASS]`.
    pub fn member_turn_ended(&mut self, id: u64, start: usize, cx: &mut Cx<Self>) {
        let (chat, bot, private, message, can_plan, prev_seen, exchanges) = {
            let mut s = self.sm();
            let can_plan = s.bot_runtime.group_turn_can_plan.remove(&id).unwrap_or(false);
            let prev_seen = s.bot_runtime.group_seen_backup.remove(&id);
            let exchanges = s.bot_runtime.active_peer_exchanges.remove(&id).unwrap_or_default();
            let Some(member) = s.thread(id) else { return };
            let (Some(chat), Some(bot)) = (member.member_of, member.bot.as_deref()) else { return };
            let private = s.thread(chat).is_some_and(Thread::is_bot_chat);
            let mut message = member_reply(&member.items, member.id, start..member.items.len(), bot, private);
            if message.is_none() && !exchanges.is_empty() {
                let mut m = GroupMessage::bot(bot, String::new(), false);
                m.thread = Some(member.id);
                m.work = Some(start..member.items.len());
                message = Some(m);
            }
            if let Some(m) = message.as_mut() {
                m.direct_messages = exchanges.clone();
            }
            (chat, bot.to_owned(), private, message, can_plan, prev_seen, exchanges)
        };
        let _ = exchanges;
        match message {
            Some(mut message) => {
                if message.error {
                    if private {
                        self.post_to_group(chat, &bot, message, cx);
                    } else {
                        self.handle_group_member_failure(chat, &bot, can_plan, prev_seen, message.text, cx);
                    }
                    return;
                }

                // Mark healthy on any successful non-error turn.
                agc_core::mark_healthy(&mut self.sm().bot_runtime.bot_health, &bot);

                // Check for acting leader's silent `<agc-plan ... />` directive.
                if !private && can_plan {
                    let parsed = {
                        let s = self.s();
                        s.thread(chat).and_then(|t| {
                            let group = t.group.as_ref()?;
                            let group_def = group.group.as_deref().and_then(|gid| s.store.group(gid));
                            let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
                            let agc_room = bots::build_agc_room(
                                &t.title,
                                group_def,
                                group,
                                &members,
                                bots::MAX_BOT_HOPS,
                                t.chat_workspace(),
                                &s.bot_runtime.bot_health,
                            );
                            agc_core::extract_plan(&message.text, &agc_room.members, &s.bot_runtime.bot_health, agc_core::now_secs())
                        })
                    };
                    if let Some(plan) = parsed {
                        if plan.cleaned_text.is_empty() {
                            // Pure silent scheduling: rewind `seen` so the leader can still participate
                            // if `@all` includes itself, and suppress posting any leader relay bubble.
                            if let Some(prev) = prev_seen {
                                let mut s = self.sm();
                                if let Some(group) = s.thread_mut(chat).and_then(|t| t.group.as_mut()) {
                                    group.seen.insert(bot.clone(), prev);
                                }
                            }
                            let _ = self.dispatch_group_targets(chat, plan.targets, plan.dispatch_order, true, cx);
                            self.s().store.save();
                            cx.emit(HubEvent::ThreadChanged(chat));
                            cx.notify();
                            return;
                        } else {
                            message.text = plan.cleaned_text;
                            {
                                let mut s = self.sm();
                                if let Some(thread) = s.thread_mut(chat) {
                                    thread.updated_at = crate::threads::now_secs();
                                    if let Some(group) = thread.group.as_mut() {
                                        group.messages.push(message);
                                        if group.seen.get(&bot).copied() == Some(group.messages.len() - 1) {
                                            group.seen.insert(bot.clone(), group.messages.len());
                                        }
                                    }
                                }
                                save_group_transcript(&s, chat);
                            }
                            let _ = self.dispatch_group_targets(chat, plan.targets, plan.dispatch_order, false, cx);
                            self.s().store.save();
                            cx.emit(HubEvent::ThreadChanged(chat));
                            cx.emit(HubEvent::TurnFinished);
                            cx.notify();
                            return;
                        }
                    }
                }

                self.post_to_group(chat, &bot, message, cx);
            }
            None => {
                agc_core::mark_healthy(&mut self.sm().bot_runtime.bot_health, &bot);
                // The member replied `[PASS]` (or stayed silent): still advance
                // any queued members waiting their turn.
                if self.has_queued_group_members(chat) {
                    let _ = self.advance_group_queue(chat, cx);
                }
            }
        }
    }

    /// A member's prompt could not be sent: update health, perform leader failover if applicable,
    /// or post the failure to the group and continue the queue.
    pub fn member_failed(&mut self, id: u64, turn_id: &str, error: String, cx: &mut Cx<Self>) {
        let (group_id, bot, private, can_plan, prev_seen) = {
            let mut s = self.sm();
            let can_plan = s.bot_runtime.group_turn_can_plan.remove(&id).unwrap_or(false);
            let prev_seen = s.bot_runtime.group_seen_backup.remove(&id);
            if let Some(prompts) = s.pending_prompts.get_mut(&id) {
                prompts.retain(|p| p.turn_id != turn_id);
                if prompts.is_empty() {
                    s.pending_prompts.remove(&id);
                }
            }
            let Some((group_id, bot)) = s.thread(id).and_then(|t| Some((t.member_of?, t.bot.clone()?))) else {
                return;
            };
            let private = s.thread(group_id).is_some_and(Thread::is_bot_chat);
            (group_id, bot, private, can_plan, prev_seen)
        };
        if private {
            let message = GroupMessage::bot(&bot, error, true);
            self.post_to_group(group_id, &bot, message, cx);
        } else {
            self.handle_group_member_failure(group_id, &bot, can_plan, prev_seen, error, cx);
        }
        self.dispatch_prompt(id, false, cx);
    }

    /// Circuit-break a failed group member and automatically fail over to the next
    /// healthy acting leader when a planning turn fails.
    pub fn handle_group_member_failure(
        &mut self,
        group_id: u64,
        bot: &str,
        can_plan: bool,
        prev_seen: Option<usize>,
        error: String,
        cx: &mut Cx<Self>,
    ) {
        let now = agc_core::now_secs();
        let next_leader: Option<String> = {
            let mut s = self.sm();
            agc_core::mark_failed(&mut s.bot_runtime.bot_health, bot, &error, now);
            if can_plan {
                let tried = s.bot_runtime.group_planning_tried.entry(group_id).or_default();
                if !tried.iter().any(|b| b == bot) {
                    tried.push(bot.to_string());
                }
                let excluded = tried.clone();
                if let Some(prev) = prev_seen
                    && let Some(group) = s.thread_mut(group_id).and_then(|t| t.group.as_mut())
                {
                    group.seen.insert(bot.to_string(), prev);
                }
                s.thread(group_id).and_then(|t| {
                    let group = t.group.as_ref()?;
                    let group_def = group.group.as_deref().and_then(|gid| s.store.group(gid));
                    let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
                    let agc_room = bots::build_agc_room(
                        &t.title,
                        group_def,
                        group,
                        &members,
                        bots::MAX_BOT_HOPS,
                        t.chat_workspace(),
                        &s.bot_runtime.bot_health,
                    );
                    agc_room.elect_leader(now, &excluded, false).map(str::to_string)
                })
            } else {
                None
            }
        };

        if let Some(next_id) = next_leader {
            // Silent leader failover: hand off scheduling/answering to the next healthy member.
            let _ = self.wake_member(group_id, &next_id, true, true, cx);
            cx.emit(HubEvent::ThreadChanged(group_id));
            cx.notify();
            return;
        }

        let message = GroupMessage::bot(bot, error, true);
        self.post_to_group(group_id, bot, message, cx);

        // If a non-leader worker failed and the queue is empty, let the healthy acting
        // leader step in once (if hop budget allows) so the user isn't left stranded.
        if !can_plan && !self.has_queued_group_members(group_id) {
            let fallback_leader: Option<String> = {
                let mut s = self.sm();
                let hops = s.bot_runtime.group_hops.get(&group_id).copied().unwrap_or(0);
                if hops == 0 {
                    None
                } else {
                    let leader = s.thread(group_id).and_then(|t| {
                        let group = t.group.as_ref()?;
                        let group_def = group.group.as_deref().and_then(|gid| s.store.group(gid));
                        let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
                        let agc_room = bots::build_agc_room(
                            &t.title,
                            group_def,
                            group,
                            &members,
                            hops,
                            t.chat_workspace(),
                            &s.bot_runtime.bot_health,
                        );
                        agc_room
                            .elect_leader(now, &[bot.to_string()], false)
                            .map(str::to_string)
                    });
                    if leader.is_some()
                        && let Some(h) = s.bot_runtime.group_hops.get_mut(&group_id)
                    {
                        *h = h.saturating_sub(1);
                    }
                    leader
                }
            };
            if let Some(leader_id) = fallback_leader {
                let _ = self.wake_member(group_id, &leader_id, true, false, cx);
            }
        }
    }

    pub fn post_to_group(&mut self, group_id: u64, bot: &str, message: GroupMessage, cx: &mut Cx<Self>) {
        let im_notify = {
            let s = self.s();
            s.thread(group_id).and_then(|thread| {
                let bot_name = s
                    .store
                    .bot(bot)
                    .map(|b| b.name.clone())
                    .unwrap_or_else(|| bot.to_string());
                if let Some(ref bot_id) = thread.bot {
                    Some(("bot".to_string(), bot_id.clone(), bot_name, false))
                } else {
                    thread
                        .group
                        .as_ref()
                        .and_then(|g| g.group.clone())
                        .map(|gid| ("group".to_string(), gid, bot_name, true))
                }
            })
        };
        let im_message = message.clone();
        let (wake, dispatch_order): (Vec<agc_core::RouteTarget>, bots::DispatchOrder) = {
            let mut s = self.sm();
            let Some(thread) = s.thread(group_id) else { return };
            let Some(group) = thread.group.as_ref() else { return };
            let members: Vec<Bot> = group.bots.iter().filter_map(|b| s.store.bot(b).cloned()).collect();
            let group_def = group.group.as_deref().and_then(|gid| s.store.group(gid));
            let hops = s.bot_runtime.group_hops.get(&group_id).copied().unwrap_or(0);
            let decision = if message.error || message.work_only() {
                agc_core::RouteDecision::default()
            } else {
                let agc_room = bots::build_agc_room(
                    &thread.title,
                    group_def,
                    group,
                    &members,
                    hops,
                    thread.chat_workspace(),
                    &s.bot_runtime.bot_health,
                );
                let agc_msg = bots::to_agc_message(&message);
                agc_core::Router::route_agent_message(&agc_room, bot, &agc_msg)
            };
            let is_question = !message.error
                && !message.work_only()
                && decision.targets.is_empty()
                && agc_core::looks_like_question(&message.text);
            let thread = s.thread_mut(group_id).expect("the group is there");
            thread.updated_at = crate::threads::now_secs();
            let group = thread.group.as_mut().expect("a group");
            group.messages.push(message);
            // It has seen what it wrote.
            if group.seen.get(bot).copied() == Some(group.messages.len() - 1) {
                group.seen.insert(bot.to_string(), group.messages.len());
            }
            if is_question {
                group.last_question_by = Some(bot.to_string());
            } else if !decision.targets.is_empty() {
                group.last_question_by = None;
            }
            if !s.is_shown(group_id) {
                s.unread.insert(group_id);
            }
            save_group_transcript(&s, group_id);
            let hops_entry = s.bot_runtime.group_hops.entry(group_id).or_insert(0);
            *hops_entry = hops_entry.saturating_sub(decision.hops_consumed);
            (decision.targets, decision.dispatch_order)
        };
        if !wake.is_empty() {
            let _ = self.dispatch_group_targets(group_id, wake, dispatch_order, false, cx);
        } else if self.has_queued_group_members(group_id) {
            let _ = self.advance_group_queue(group_id, cx);
        }
        self.s().store.save();
        if let Some((target_kind, target_id, bot_name, is_group)) = im_notify {
            crate::im_bridge::notify_group_reply(
                group_id,
                &target_kind,
                &target_id,
                &bot_name,
                is_group,
                &im_message,
            );
        }
        cx.emit(HubEvent::ThreadChanged(group_id));
        cx.emit(HubEvent::TurnFinished);
        cx.notify();
    }

    /// Stop every bot working in group chat `id`, and what is queued for them.
    pub fn stop_group(&mut self, id: u64, cx: &mut Cx<Self>) {
        let members: Vec<u64> = self
            .s()
            .thread(id)
            .and_then(|t| t.group.as_ref())
            .map(|g| g.members.values().copied().collect())
            .unwrap_or_default();
        self.sm().bot_runtime.group_hops.insert(id, 0);
        self.sm().bot_runtime.group_queue.remove(&id);
        self.sm().bot_runtime.group_planning_tried.remove(&id);
        for member in members {
            let waiting: Vec<String> = self
                .s()
                .pending_prompts
                .get(&member)
                .map(|p| p.iter().filter(|p| !p.is_submitted()).map(|p| p.turn_id.clone()).collect())
                .unwrap_or_default();
            for turn in waiting {
                self.remove_pending_prompt(member, &turn, cx);
            }
            self.stop(member, cx);
        }
    }

}
