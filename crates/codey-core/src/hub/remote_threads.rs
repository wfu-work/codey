//! Remote thread transport, transcript caching and device handoff.

use super::*;

impl Engine {
    /// Queue `message` on thread `id`, which `machine` keeps: it is sent
    /// there, and shows here as that device has it.
    pub fn enqueue_remote(&mut self, id: u64, machine: String, message: UserMessage, cx: &mut Cx<Self>) -> String {
        let pending = PendingPrompt::new(message);
        let turn_id = pending.turn_id.clone();
        {
            let mut s = self.sm();
            s.remote.outbox.entry(id).or_default().push(pending);
            s.rebuild_pending(id);
        }
        self.send_remote(id, machine, turn_id.clone(), cx);
        self.s().store.save();
        turn_id
    }

    /// Send the message `turn_id` waiting here to `machine`.
    pub fn send_remote(&mut self, id: u64, machine: String, turn_id: String, cx: &mut Cx<Self>) {
        let (thread, message) = {
            let mut s = self.sm();
            let Some(mut thread) = s.thread(id).map(Thread::meta_clone) else { return };
            thread.machine = None;
            thread.machine_name = None;
            let Some(prompt) = s.remote.outbox.get_mut(&id).and_then(|o| o.iter_mut().find(|p| p.turn_id == turn_id)) else {
                return;
            };
            prompt.state = PromptState::Sending;
            let message = prompt.message.clone();
            s.rebuild_pending(id);
            (thread, message)
        };
        cx.spawn(async move |this, cx| {
            let mut message = message;
            let mut result = Ok(serde_json::Value::Null);
            if !message.images.is_empty() {
                match resolve_attachments_for_target(
                    Some(&machine),
                    &message.images,
                    &message.attachment_machines,
                )
                .await
                {
                    Ok(paths) => {
                        message.images = paths;
                        message.attachment_machines.clear();
                    }
                    Err(err) => result = Err(err),
                }
            }
            if result.is_ok() {
                let params = serde_json::json!({ "thread": thread, "turn_id": turn_id, "message": message });
                result = live::ask(machine.clone(), "threads.prompt", params).await;
            }
            this.update(cx, |this, cx| {
                let mut s = this.sm();
                let error = match result {
                    Ok(reply) => {
                        // What the owner queues now, until it says more.
                        if let Ok(live) = serde_json::from_value::<live::Live>(reply["live"].clone()) {
                            s.remote.pending.insert(id, live.pending);
                        }
                        if let Some(outbox) = s.remote.outbox.get_mut(&id) {
                            outbox.retain(|p| p.turn_id != turn_id);
                            if outbox.is_empty() {
                                s.remote.outbox.remove(&id);
                            }
                        }
                        None
                    }
                    Err(err) => {
                        if let Some(prompt) = s.remote.outbox.get_mut(&id).and_then(|o| o.iter_mut().find(|p| p.turn_id == turn_id)) {
                            prompt.state = PromptState::Failed(err.clone());
                        }
                        Some(err)
                    }
                };
                s.rebuild_pending(id);
                drop(s);
                if let Some(err) = error {
                    this.finish_task_run(&turn_id, Some(err), cx);
                }
                cx.emit(HubEvent::ThreadChanged(id));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }



    /// Load an unloaded remote thread's transcript on demand, or touch its LRU
    /// entry if already loaded in memory. For a remote bot/group chat, also
    /// loads its unloaded member/topic threads so inline tool work displays.
    pub fn load_remote_thread(&mut self, id: u64, cx: &mut Cx<Self>) {
        let mut s = self.sm();
        let Some(machine) = s.remote_owner(id) else { return };
        s.remote.last_requested = Some(id);
        let mut targets = vec![id];
        if s.thread(id).is_some_and(|t| t.group.is_some()) {
            let members: Vec<u64> = s
                .store
                .threads
                .iter()
                .filter(|t| t.machine.as_deref() == Some(machine.as_str()) && t.member_of == Some(id))
                .map(|t| t.id)
                .collect();
            targets.extend(members);
        }
        let mut to_fetch = Vec::new();
        let mut changed = Vec::new();
        for target in targets {
            if !s.remote.unloaded.contains_key(&target) {
                if let Some(bytes) = s.thread(target).filter(|t| !t.items.is_empty()).map(|t| estimate_items_bytes(&t.items)) {
                    s.touch_remote_lru(target, bytes);
                }
                continue;
            }
            let cleared_err = s.remote.errors.remove(&target).is_some();
            let started = s.remote.loading.insert(target);
            to_fetch.push(target);
            if started || cleared_err {
                changed.push(target);
            }
        }
        drop(s);
        for target in to_fetch {
            live::refetch(machine.clone(), target);
        }
        if !changed.is_empty() {
            for target in changed {
                cx.emit(HubEvent::ThreadChanged(target));
            }
            cx.notify();
        }
    }

    pub fn apply_fetch_failed(&mut self, machine: String, id: u64, error: String, cx: &mut Cx<Self>) {
        let mut s = self.sm();
        if !s.thread(id).is_some_and(|t| t.machine.as_deref() == Some(machine.as_str())) {
            s.remote.loading.remove(&id);
            return;
        }
        s.remote.loading.remove(&id);
        if s.remote.unloaded.contains_key(&id) {
            s.remote.errors.insert(id, error);
        }
        drop(s);
        cx.emit(HubEvent::ThreadChanged(id));
        cx.notify();
    }

    /// What `machine` says about one of its threads shown here.
    pub fn apply_update(&mut self, machine: String, update: live::Update, cx: &mut Cx<Self>) {
        let id = update.id;
        if update.meta.as_ref().is_some_and(|t| t.id != id) { return; }
        if update.deleted {
            let theirs = self.s().thread(id).is_some_and(|t| t.machine.as_deref() == Some(machine.as_str()));
            live::forget(&machine, id);
            if theirs {
                self.remove_thread(id, false, cx);
            }
            return;
        }
        let mut s = self.sm();
        // The same thread through a route to its device that is gone: this
        // route takes its place.
        let stale = s.thread(id).and_then(|t| t.machine.clone()).filter(|old| *old != machine && s.machine_gone(old));
        let mut route_dropped = false;
        if let Some(old) = &stale {
            if let Some(existing) = s.thread_mut(id) {
                existing.machine = Some(machine.clone());
            }
            route_dropped = s.drop_route(old);
        }
        let name = s.machine_name(&machine, None);
        let parent = s.parent_chat(id).or_else(|| update.meta.as_ref().and_then(|t| t.member_of));
        let old_group_messages = s.thread(id).and_then(|t| t.group.as_ref()).map_or(0, |g| g.messages.len());
        let had_thread = s.thread(id).is_some();
        let shown = s.is_shown(id) || parent.is_some_and(|p| s.is_shown(p));
        let current_tab = s.is_current_tab(id) || parent.is_some_and(|p| s.is_current_tab(p));
        let wants_transcript = shown
            || current_tab
            || s.remote.last_requested == Some(id)
            || parent.is_some_and(|p| s.remote.last_requested == Some(p))
            || s.remote.loading.contains(&id);
        let was_unloaded = s.remote.unloaded.get(&id).cloned();
        let is_full = update.from == 0
            && update.items.len() == update.len
            && (update.len == 0 || crate::sync::wire_content_hash(&update.items) == update.content.max(1));
        let update_len = update.len;
        let update_content = update.content;
        let update_running = update.live.running;

        let mut loaded_bytes: Option<usize> = None;
        let mut mark_unloaded: Option<RemoteTranscript> = None;
        let mut clear_unloaded = false;
        let mut need_fetch = false;
        let mut items_changed = false;

        let grew = match s.thread_mut(id) {
            // Another thread that happens to share the id: leave it.
            Some(existing) if existing.machine.as_deref() != Some(machine.as_str()) => return,
            Some(existing) => {
                if let Some(prev) = was_unloaded {
                    if is_full {
                        existing.items = update.items;
                        if let Some(mut meta) = update.meta {
                            meta.items = std::mem::take(&mut existing.items);
                            meta.machine = Some(machine.clone());
                            meta.machine_name = existing.machine_name.take().or(Some(name));
                            *existing = meta;
                        }
                        clear_unloaded = true;
                        items_changed = true;
                        if !existing.items.is_empty() {
                            loaded_bytes = Some(estimate_items_bytes(&existing.items));
                        }
                        update_len > prev.len
                    } else {
                        if let Some(mut meta) = update.meta {
                            meta.items = Vec::new();
                            meta.machine = Some(machine.clone());
                            meta.machine_name = existing.machine_name.take().or(Some(name));
                            *existing = meta;
                        }
                        if update_len == 0 {
                            clear_unloaded = true;
                        } else {
                            mark_unloaded = Some(RemoteTranscript { len: update_len, content: update_content });
                            need_fetch = wants_transcript;
                        }
                        update_len > prev.len
                    }
                } else {
                    let before = existing.items.len();
                    let prefix_ok = update.from <= existing.items.len();
                    if prefix_ok {
                        existing.items.truncate(update.from);
                        existing.items.extend(update.items);
                    }
                    if let Some(mut meta) = update.meta {
                        meta.items = std::mem::take(&mut existing.items);
                        meta.machine = Some(machine.clone());
                        meta.machine_name = existing.machine_name.take().or(Some(name));
                        *existing = meta;
                    }
                    let intact = prefix_ok
                        && existing.items.len() == update_len
                        && (update_len == 0 || crate::sync::wire_content_hash(&existing.items) == update_content.max(1));
                    items_changed = existing.items.len() != before;
                    if intact {
                        clear_unloaded = true;
                        if !existing.items.is_empty() {
                            loaded_bytes = Some(estimate_items_bytes(&existing.items));
                        }
                    } else if wants_transcript || update_running {
                        need_fetch = true;
                    } else {
                        // A background thread drifted while nobody looked: drop
                        // its stale items and load fresh on demand when opened.
                        existing.items.clear();
                        existing.items.shrink_to_fit();
                        mark_unloaded = Some(RemoteTranscript { len: update_len, content: update_content });
                        items_changed = true;
                    }
                    update_len > before
                }
            }
            None => {
                let Some(mut thread) = update.meta else {
                    drop(s);
                    live::refetch(machine, id);
                    return;
                };
                thread.machine = Some(machine.clone());
                thread.machine_name = Some(name);
                let grew = if is_full {
                    thread.items = update.items;
                    clear_unloaded = true;
                    items_changed = !thread.items.is_empty();
                    if !thread.items.is_empty() {
                        loaded_bytes = Some(estimate_items_bytes(&thread.items));
                    }
                    !thread.items.is_empty()
                } else {
                    // Keep metadata in memory right away so the sidebar matches
                    // the owner; fetch the transcript on demand when opened.
                    thread.items.clear();
                    mark_unloaded = Some(RemoteTranscript { len: update_len, content: update_content });
                    need_fetch = wants_transcript;
                    false
                };
                s.store.threads.push(thread);
                grew
            }
        };

        if clear_unloaded {
            s.remote.unloaded.remove(&id);
            s.remote.loading.remove(&id);
            s.remote.errors.remove(&id);
            if let Some(bytes) = loaded_bytes {
                s.touch_remote_lru(id, bytes);
            } else {
                s.remote.lru.remove(&id);
            }
        } else if let Some(remote) = mark_unloaded {
            s.remote.lru.remove(&id);
            s.remote.unloaded.insert(id, remote);
        }

        if need_fetch {
            s.remote.errors.remove(&id);
            s.remote.loading.insert(id);
            live::refetch(machine.clone(), id);
        }

        // What the owner is doing with it.
        let live = update.live;
        let was_running = s.running.contains(&id);
        if live.running {
            s.running.insert(id);
        } else {
            s.running.remove(&id);
        }
        match &live.note {
            Some(note) => {
                s.notes.insert(id, note.clone());
            }
            None => {
                s.notes.remove(&id);
            }
        }
        if live.steer {
            s.remote.steer.insert(id);
        } else {
            s.remote.steer.remove(&id);
        }
        s.remote.pending.insert(id, live.pending);
        s.rebuild_pending(id);
        if live.tasks.is_empty() {
            s.scheduler.tasks.remove(&id);
        } else {
            s.scheduler.tasks.insert(id, live.tasks);
        }
        match live.member_turn {
            Some(turn) => {
                s.member_turns.insert(id, turn);
            }
            None => {
                s.member_turns.remove(&id);
            }
        }
        let finished = was_running && !live.running;
        let messages_grew = had_thread
            && s.thread(id)
                .and_then(|t| t.group.as_ref())
                .is_some_and(|g| g.messages.len() > old_group_messages && g.messages.last().is_some_and(|m| m.from.is_some()));
        if parent.is_none() && (grew || messages_grew || finished) && !shown && !live.running {
            s.unread.insert(id);
        }
        let task_ends: Vec<(String, Option<String>)> = live
            .ended
            .iter()
            .filter(|end| s.scheduler.task_runs.contains_key(&end.turn_id))
            .map(|end| (end.turn_id.clone(), end.error.clone()))
            .collect();
        if let Some(thread) = s.thread(id) {
            live::applied(&machine, thread);
        }
        let evicted = s.evict_remote_transcripts(REMOTE_CACHE_MAX_THREADS, REMOTE_CACHE_MAX_BYTES);
        // Saved once it settles or grows (or workspaces change), not with every streamed word.
        let ws_before = s.store.workspaces.len();
        s.store.ensure_workspaces(&remote::this_name());
        if items_changed || s.store.workspaces.len() != ws_before {
            s.store.save();
        }
        drop(s);
        for (turn_id, error) in task_ends {
            self.finish_task_run(&turn_id, error, cx);
        }
        if route_dropped {
            self.announce(HubEvent::WorkspacesChanged, cx);
        }
        if finished {
            cx.emit(HubEvent::TurnFinished);
        }
        for evicted_id in evicted {
            cx.emit(HubEvent::ThreadChanged(evicted_id));
        }
        cx.emit(HubEvent::ThreadChanged(id));
        cx.notify();
    }

    /// Every thread `machine` has: those shown here that it lacks are gone,
    /// and any missing or drifted records are reconciled.
    pub fn apply_listed(&mut self, machine: String, listed: Vec<live::Listed>, cx: &mut Cx<Self>) {
        let ids: HashSet<u64> = listed.iter().map(|l| l.id).collect();
        let gone: Vec<u64> = {
            let s = self.s();
            s.store
                .threads
                .iter()
                .filter(|t| t.machine.as_deref() == Some(machine.as_str()) && !ids.contains(&t.id))
                // One made here whose first message is still on its way.
                .filter(|t| (!t.items.is_empty() || t.group.is_some() || s.remote.unloaded.contains_key(&t.id)) && !s.remote.outbox.contains_key(&t.id))
                .map(|t| t.id)
                .collect()
        };
        for id in gone {
            live::forget(&machine, id);
            self.remove_thread(id, false, cx);
        }
        let mut to_fetch = Vec::new();
        let mut changed = Vec::new();
        {
            let mut s = self.sm();
            for item in &listed {
                let wants = s.is_shown(item.id)
                    || s.is_current_tab(item.id)
                    || s.remote.last_requested == Some(item.id);
                let running = s.running.contains(&item.id);
                match s.thread(item.id).map(|t| (t.machine.as_deref() == Some(machine.as_str()), t.items.len(), crate::sync::wire_content_hash(&t.items))) {
                    None => {
                        // Owner has a thread whose metadata did not arrive yet.
                        to_fetch.push(item.id);
                    }
                    Some((false, _, _)) => {}
                    Some((true, _, _)) if s.remote.unloaded.contains_key(&item.id) => {
                        if item.len == 0 {
                            s.remote.unloaded.remove(&item.id);
                            s.remote.loading.remove(&item.id);
                            s.remote.errors.remove(&item.id);
                            changed.push(item.id);
                        } else {
                            s.remote.unloaded.insert(item.id, RemoteTranscript { len: item.len, content: item.content });
                            if wants {
                                s.remote.errors.remove(&item.id);
                                s.remote.loading.insert(item.id);
                                to_fetch.push(item.id);
                                changed.push(item.id);
                            }
                        }
                    }
                    Some((true, len, hash)) => {
                        let intact = len == item.len && (item.len == 0 || hash == item.content.max(1));
                        if !intact {
                            if wants || running {
                                s.remote.errors.remove(&item.id);
                                s.remote.loading.insert(item.id);
                                to_fetch.push(item.id);
                                changed.push(item.id);
                            } else if let Some(thread) = s.thread_mut(item.id) {
                                thread.items.clear();
                                thread.items.shrink_to_fit();
                                s.remote.lru.remove(&item.id);
                                s.remote.unloaded.insert(item.id, RemoteTranscript { len: item.len, content: item.content });
                                changed.push(item.id);
                            }
                        }
                    }
                }
            }
        }
        for id in to_fetch {
            live::refetch(machine.clone(), id);
        }
        for id in changed {
            cx.emit(HubEvent::ThreadChanged(id));
        }
        // Connected now: the workspace shows its threads, even none.
        cx.notify();
    }



    /// Codey runs on server `machine` now: what this machine kept for it
    /// (its threads and workspaces) moves there, and from then on the server
    /// keeps them. Waits while one of its turns runs from here.
    pub fn move_to_server(&mut self, machine: String, cx: &mut Cx<Self>) {
        use crate::ssh::migration::records;
        let Some(server) = crate::ssh::server_of(&machine) else { return };
        if server.core || self.migrating_servers.contains(&machine) || self.server_has_pending_work(&machine) {
            return;
        }
        self.migrating_servers.insert(machine.clone());
        let batch = records(&self.s().store, &machine);
        let snapshot = serde_json::to_value(&batch);
        cx.spawn(async move |this, cx| {
            let service = agl_bridge::backend_for(Some(&machine), crate::sync::SERVICE);
            let transfer = async {
                for mut record in batch {
                    record.transfer_assets(&machine).await?;
                    service.call("ssh.import", serde_json::json!({ "source": server.id, "record": record })).await?;
                }
                Ok::<(), anyhow::Error>(())
            }.await;
            this.update(cx, |this, cx| {
                this.migrating_servers.remove(&machine);
                if let Err(err) = transfer {
                    eprintln!("codey: importing legacy data on {machine}: {err:#}");
                    return;
                }
                // The network yielded: edits, a new thread or a pending turn
                // mean the source still owns its data. A retry sends the delta.
                let current = records(&this.s().store, &machine);
                if snapshot.is_err() || snapshot.ok() != serde_json::to_value(&current).ok() || this.server_has_pending_work(&machine) {
                    return;
                }
                if let Err(err) = crate::ssh::set_keeps_own(&server) {
                    eprintln!("codey: committing SSH migration: {err:#}");
                    return;
                }
                this.unload_machine(&machine, cx);
                // Keep the mounted workspace selected. save() now drops
                // the legacy rows; the first listing refreshes the view.
                this.s().store.save();
                this.announce(HubEvent::WorkspacesChanged, cx);
            }).ok();
        }).detach();
    }

    pub fn server_has_pending_work(&self, machine: &str) -> bool {
        let s = self.s();
        s.store.threads.iter().filter(|t| t.machine.as_deref() == Some(machine)).any(|t| {
            s.is_busy(t.id) || s.has_running_task(t.id) || s.pending_prompts.get(&t.id).is_some_and(|q| !q.is_empty())
        })
    }

    /// `machine` went out of reach: its threads are its own, so nothing of
    /// them stays here (they come back, as it has them, when it does). Its
    /// workspaces stay listed, to show it as unavailable. Tabs and tasks
    /// that point at its threads are kept for then.
    pub fn unload_machine(&mut self, machine: &str, cx: &mut Cx<Self>) {
        let mut s = self.sm();
        let ids: Vec<u64> =
            s.store.threads.iter().filter(|t| t.machine.as_deref() == Some(machine)).map(|t| t.id).collect();
        for id in &ids {
            if let Some(session) = s.sessions.remove(id) {
                agl_bridge::backend(session.machine.as_deref()).close(session.id);
            }
            s.running.remove(id);
            s.member_turns.remove(id);
            s.remote.pending.remove(id);
            s.remote.steer.remove(id);
            s.remote.recent_ends.remove(id);
            s.notes.remove(id);
            s.unread.remove(id);
            s.scheduler.tasks.remove(id);
            s.remote.unloaded.remove(id);
            s.remote.loading.remove(id);
            s.remote.errors.remove(id);
            s.remote.lru.remove(id);
            if s.remote.last_requested == Some(*id) {
                s.remote.last_requested = None;
            }
            live::forget(machine, *id);
        }
        // A message still on its way there fails, rather than vanish.
        let waiting: Vec<u64> = ids.iter().copied().filter(|id| s.remote.outbox.contains_key(id)).collect();
        s.store.threads.retain(|t| t.machine.as_deref() != Some(machine) || waiting.contains(&t.id));
        s.store.bots.retain(|b| b.device.as_deref() != Some(machine));
        s.store.groups.retain(|g| g.device.as_deref() != Some(machine));
        let tasks_before = s.store.tasks.len();
        s.store.tasks.retain(|t| t.device.as_deref() != Some(machine));
        let tasks_dropped = s.store.tasks.len() != tasks_before;
        drop(s);
        for id in ids {
            cx.emit(HubEvent::ThreadChanged(id));
        }
        if tasks_dropped {
            self.announce(HubEvent::TasksChanged, cx);
        }
        cx.notify();
    }

    /// Drop a thread; `propagate` also deletes it on the device it runs on.
    pub fn remove_thread(&mut self, id: u64, propagate: bool, cx: &mut Cx<Self>) {
        // A group chat takes its bots' work with it; a bot's work leaves its group.
        let (members, group, entity) = {
            let s = self.s();
            (
                // Its bots' threads, a private chat's earlier topics too.
                s.store.threads.iter().filter(|t| t.member_of == Some(id)).map(|t| t.id).collect::<Vec<_>>(),
                s.thread(id).and_then(|t| t.member_of),
                // A group goes with its chat.
                s.thread(id).filter(|t| t.is_group_chat()).and_then(|t| t.group.as_ref()?.group.clone()),
            )
        };
        if let Some(entity) = &entity {
            self.sm().store.groups.retain(|g| &g.id != entity);
        }
        for member in members {
            self.remove_thread(member, false, cx);
        }
        if let Some(group) = group
            && let Some(g) = self.sm().thread_mut(group).and_then(|t| t.group.as_mut())
        {
            g.members.retain(|_, m| *m != id);
            g.topics.retain(|t| t.thread != id);
            cx.emit(HubEvent::ThreadChanged(group));
        }
        self.sm().bot_runtime.group_hops.remove(&id);
        self.sm().bot_runtime.group_queue.remove(&id);
        self.sm().bot_runtime.group_planning_tried.remove(&id);
        self.sm().bot_runtime.group_turn_can_plan.remove(&id);
        self.sm().bot_runtime.group_seen_backup.remove(&id);
        self.sm().bot_runtime.active_peer_exchanges.remove(&id);
        let mut s = self.sm();
        if let Some(session) = s.sessions.remove(&id) {
            agl_bridge::backend(session.machine.as_deref()).close(session.id);
        }
        s.running.remove(&id);
        s.release_shared_project(id);
        s.member_turns.remove(&id);
        s.remote.pending.remove(&id);
        s.remote.steer.remove(&id);
        s.remote.recent_ends.remove(&id);
        s.scheduler.tasks.remove(&id);
        s.scheduler.tasks_seen_at.remove(&id);
        s.remote.outbox.remove(&id);
        s.remote.unloaded.remove(&id);
        s.remote.loading.remove(&id);
        s.remote.errors.remove(&id);
        s.remote.lru.remove(&id);
        if s.remote.last_requested == Some(id) {
            s.remote.last_requested = None;
        }
        if let Some(prompts) = s.pending_prompts.remove(&id) {
            for prompt in prompts {
                delete_pasted_images(&prompt.message.images);
            }
        }
        let thread_machine = s.thread(id).and_then(|t| t.machine.clone());
        if let Some(thread) = s.thread(id) {
            if let Some(machine) = thread.machine.as_deref().filter(|_| propagate) {
                crate::sync::deleted(machine, id, thread.project.clone().zip(thread.worktree.clone()));
            }
            delete_thread_files(thread);
            // Another machine's worktree is that machine's to remove, and
            // one another thread still works in stays.
            let shared = |w: &Worktree| s.store.threads.iter().any(|t| t.id != id && t.worktree.as_ref().is_some_and(|o| o.same(w)));
            if let Some(worktree) = thread.worktree.clone().filter(|w| thread.machine.is_none() && !shared(w)) {
                drop(rt::blocking(move || worktree.cleanup()));
            }
        }
        s.store.threads.retain(|t| t.id != id);
        for set in &mut s.store.tabs {
            set.retain_threads(|t| t != id);
        }
        s.unread.remove(&id);
        // A task that continued this thread has nowhere to run; one that was
        // running in it will never hear how the turn ended.
        let tasks = s.store.tasks.len();
        s.store.tasks.retain(|task| {
            let same_owner = match (&task.device, &thread_machine) {
                (None, machine) => crate::threads::kept_here(machine.as_deref()),
                (Some(device), Some(machine)) => device == machine,
                _ => false,
            };
            if !same_owner {
                return true;
            }
            match &task.target {
                Target::Thread(thread) => *thread != id,
                // A group goes with its chat, and its tasks with it.
                Target::Group(group) => entity.as_ref() != Some(group),
                Target::NewThread | Target::Bot(_) => true,
            }
        });
        let mut tasks_changed = s.store.tasks.len() != tasks;
        let stranded: Vec<String> = s.scheduler.task_runs.iter().filter(|(_, run)| run.1 == id).map(|(turn, _)| turn.clone()).collect();
        for turn in stranded {
            if let Some((task_id, _)) = s.scheduler.task_runs.remove(&turn)
                && let Some(task) = s.store.tasks.iter_mut().find(|task| task.id == task_id)
            {
                task.last_status = RunStatus::Failed;
                task.last_error = Some(t("The thread was deleted during the run.").into());
                tasks_changed = true;
                s.close_task_row(&task_id);
            }
        }
        s.store.save();
        drop(s);
        cx.emit(HubEvent::ThreadRemoved(id));
        if tasks_changed {
            cx.emit(HubEvent::TasksChanged);
        }
        cx.notify();
    }

}
