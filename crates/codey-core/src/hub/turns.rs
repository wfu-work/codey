//! Local and remote turn admission, session startup and prompt controls.

use super::*;

impl Engine {
    // ---- Turns --------------------------------------------------------------

    /// Queue `message` on thread `id` and send it when the agent can take
    /// it; the id of the turn it will be.
    pub fn enqueue(&mut self, id: u64, mut message: UserMessage, cx: &mut Cx<Self>) -> String {
        // Tasks that ended before this message have been seen.
        self.sm().scheduler.tasks_seen_at.insert(id, agl::protocol::now_ms());
        let owner = self.s().remote_owner(id);
        if let Some(machine) = owner {
            return self.enqueue_remote(id, machine, message, cx);
        }
        let unarchived = {
            let mut s = self.sm();
            s.thread_mut(id).is_some_and(Thread::resume_from_message)
        };
        if message.compact_first {
            message.compact_first = false;
            if !message.text.trim().eq_ignore_ascii_case("/compact") {
                let compact = PendingPrompt::new(UserMessage::from("/compact"));
                self.sm().pending_prompts.entry(id).or_default().push_back(compact);
            }
        }
        let pending = PendingPrompt::new(message);
        let turn_id = pending.turn_id.clone();
        self.sm().pending_prompts.entry(id).or_default().push_back(pending);
        self.dispatch_prompt(id, false, cx);
        self.s().store.save();
        if unarchived {
            cx.emit(HubEvent::ThreadChanged(id));
            cx.notify();
        }
        turn_id
    }

    /// Archive local threads that have been inactive longer than
    /// `store.auto_archive_days`, skipping anything busy, viewed, exempt, or
    /// bound to an enabled scheduled task.
    pub(crate) fn sweep_auto_archive(&mut self, cx: &mut Cx<Self>) -> Vec<u64> {
        self.sweep_auto_archive_at(crate::threads::now_secs(), cx)
    }

    pub(crate) fn sweep_auto_archive_at(&mut self, now: u64, cx: &mut Cx<Self>) -> Vec<u64> {
        let archived: Vec<u64> = {
            let mut s = self.sm();
            let Some(days) = s.store.auto_archive_days.filter(|&d| d > 0) else {
                return Vec::new();
            };
            let cutoff_secs = u64::from(days).saturating_mul(24 * 60 * 60);
            let task_threads: HashSet<u64> = s
                .store
                .tasks
                .iter()
                .filter(|task| task.enabled)
                .filter_map(|task| match task.target {
                    Target::Thread(tid) => Some(tid),
                    _ => None,
                })
                .collect();
            let candidates: Vec<(u64, u64)> = s
                .store
                .threads
                .iter()
                .filter(|t| {
                    crate::threads::kept_here(t.machine.as_deref())
                        && !t.settled
                        && !t.auto_archive_exempt
                        && !t.is_bot_space()
                        && !t.items.is_empty()
                        && !s.running.contains(&t.id)
                        && !s.pending_prompts.contains_key(&t.id)
                        && !s.has_running_task(t.id)
                        && !t.has_pending_approval()
                        && !task_threads.contains(&t.id)
                        && !s.is_shown(t.id)
                        && now.saturating_sub(t.last_activity_at()) >= cutoff_secs
                })
                .map(|t| (t.id, t.last_activity_at()))
                .collect();
            if candidates.is_empty() {
                return Vec::new();
            }
            let ids: HashSet<u64> = candidates.iter().map(|&(id, _)| id).collect();
            for (id, activity_at) in &candidates {
                if let Some(thread) = s.thread_mut(*id) {
                    thread.settled = true;
                    thread.settled_at = Some(*activity_at);
                }
                if let Some(session) = s.sessions.remove(id) {
                    agl_bridge::backend(session.machine.as_deref()).close(session.id);
                }
            }
            for set in &mut s.store.tabs {
                set.retain_threads(|tid| !ids.contains(&tid));
            }
            s.store.save();
            candidates.into_iter().map(|(id, _)| id).collect()
        };
        for &id in &archived {
            cx.emit(HubEvent::ThreadChanged(id));
        }
        cx.notify();
        archived
    }

    /// When `IdleCompaction::BeforeCacheExpires` is active, proactively run
    /// `/compact` on warm, idle Claude threads over 200k tokens ~2 minutes
    /// before their prompt cache expires.
    pub(crate) fn sweep_idle_compaction(&mut self, cx: &mut Cx<Self>) -> Vec<u64> {
        self.sweep_idle_compaction_at(crate::threads::now_secs(), cx)
    }

    pub(crate) fn sweep_idle_compaction_at(&mut self, now: u64, cx: &mut Cx<Self>) -> Vec<u64> {
        let targets: Vec<(u64, u64)> = {
            let s = self.s();
            if s.store.idle_compaction != crate::threads::IdleCompaction::BeforeCacheExpires {
                return Vec::new();
            }
            s.store
                .threads
                .iter()
                .filter_map(|t| {
                    if !crate::threads::kept_here(t.machine.as_deref())
                        || t.settled
                        || t.is_bot_space()
                        || s.running.contains(&t.id)
                        || s.pending_prompts.contains_key(&t.id)
                        || s.has_running_task(t.id)
                        || t.has_pending_approval()
                        || !t.idle_compaction_due(now)
                    {
                        return None;
                    }
                    let last_turn_at = t.last_turn_at()?;
                    if s.idle_compacted_turn.get(&t.id).copied() == Some(last_turn_at) {
                        return None;
                    }
                    Some((t.id, last_turn_at))
                })
                .collect()
        };
        let mut compacted = Vec::with_capacity(targets.len());
        for (id, last_turn_at) in targets {
            self.sm().idle_compacted_turn.insert(id, last_turn_at);
            self.enqueue(id, UserMessage::from("/compact"), cx);
            compacted.push(id);
        }
        compacted
    }

    /// Open the thread's agl session and subscribe to it; the session id.
    pub fn open_session(&mut self, id: u64, fresh: Option<String>, cx: &mut Cx<Self>) -> Task<Result<String, String>> {
        let s = self.s();
        let Some(thread) = s.thread(id) else {
            return Task::ready(Err("thread is gone".into()));
        };
        if thread.bot.is_some() && thread.agent.is_empty() {
            return Task::ready(Err(crate::i18n::t("Agents unavailable").into()));
        }
        let machine = thread.machine.clone();
        let agent = thread.agent.clone();
        let name = thread.session_name(fresh.as_deref());
        let previous = fresh.as_ref().and_then(|_| s.sessions.get(&id)).map(|s| (s.id.clone(), s.machine.clone()));
        // Another device's thread with no project works in a folder of its own
        // there, as one here does; a device too old to make one uses its home.
        let remote_dir = thread.machine.clone().filter(|_| thread.project.is_none()).map(|machine| {
            async move {
                // A server has no Codey to ask: the folder is made through agl.
                if crate::ssh::is_ssh(&machine) {
                    return crate::ssh::thread_dir(&machine, id).await.map(|path| serde_json::json!({ "path": path }));
                }
                agl_bridge::backend_for(Some(&machine), crate::sync::SERVICE).call("threads.dir", serde_json::json!({ "id": id })).await
            }
        });
        let mut opts = session_launch::options(thread, &s, id, fresh.is_some());
        let worktree = thread.worktree.clone();
        let branch = thread.start_branch.clone();
        let project = thread.project.clone();
        let shared_project = (machine.is_none() && worktree.is_none()).then(|| project.clone()).flatten();
        drop(s);
        if let Some(project) = shared_project.as_deref()
            && let Err(err) = self.sm().reserve_shared_project(id, project)
        {
            return Task::ready(Err(err));
        }
        cx.spawn(async move |this, cx| {
            if let Some(project) = project.filter(|_| worktree.is_some() || branch.is_some()) {
                if let Some(machine) = machine.as_deref() {
                    let checkout = agl_bridge::backend_for(Some(machine), crate::sync::SERVICE)
                        .call("git.prepare", serde_json::json!({
                            "id": id, "path": project, "worktree": worktree, "branch": branch,
                        }))
                        .await
                        .map_err(|err| format!("{err:#}"))?;
                    let cwd = checkout["cwd"].as_str().ok_or("The device did not return a checkout path")?;
                    opts.cwd = Some(cwd.into());
                } else {
                    let worktree = worktree.clone();
                    let branch = branch.clone();
                    let project = project.clone();
                    rt::blocking(move || {
                        if let Some(worktree) = worktree {
                            worktree.validate_on_host(&project)?;
                            worktree.prepare(branch.as_deref())?;
                        } else if let Some(branch) = branch {
                            git::switch_branch(&project, &branch)?;
                        }
                        Ok::<_, String>(())
                    })
                    .await?;
                }
                let (exists, shared) = this.update(cx, |this, cx| {
                    let mut state = this.sm();
                    let Some(thread) = state.thread_mut(id) else {
                        let shared = worktree.as_ref().is_some_and(|w| state.store.threads.iter()
                            .any(|t| t.worktree.as_ref().is_some_and(|other| other.same(w))));
                        return (false, shared);
                    };
                    if machine.is_some()
                        && let Some(worktree) = &mut thread.worktree
                        && worktree.checkout_dir != opts.cwd
                    {
                        worktree.checkout_dir.clone_from(&opts.cwd);
                        state.store.save();
                    }
                    cx.notify();
                    (true, false)
                }).map_err(|_| "the app is closing".to_string())?;
                if !exists {
                    // Deletion can arrive while checkout is still in flight;
                    // a worktree another thread works in stays.
                    if let Some(worktree) = worktree.filter(|_| !shared) {
                        if let Some(machine) = machine.as_deref() {
                            crate::sync::deleted(machine, id, Some((project, worktree)));
                        } else {
                            drop(rt::blocking(move || worktree.cleanup()));
                        }
                    }
                    return Err("thread is gone".into());
                }
            }
            if let Some(dir) = remote_dir
                && let Ok(reply) = dir.await {
                    opts.cwd = reply["path"].as_str().map(std::path::PathBuf::from);
                }
            let backend = agl_bridge::backend(machine.as_deref());
            if let Some((id, previous_machine)) = previous {
                agl_bridge::backend(previous_machine.as_deref()).close_for_reset(&id).await.map_err(|err| format!("{err:#}"))?;
            }
            let meta = backend.open_session(name, opts)
                .await
                .map_err(|err| format!("{err:#}"))?;
            let mut events = backend.subscribe(meta.id.clone()).await.map_err(|err| format!("{err:#}"))?;
            this.update(cx, |this, cx| {
                if this.s().thread(id).is_none() {
                    backend.close(meta.id);
                    return Err("thread is gone".into());
                }
                if let Some(epoch) = fresh {
                    let mut s = this.sm();
                    let thread = s.thread_mut(id).expect("thread checked above");
                    thread.session_epoch = Some(epoch);
                    thread.native_ids.clear();
                    let seen = thread.items.len();
                    thread.seen.values_mut().for_each(|n| *n = seen);
                    thread.seen.insert(thread.agent.clone(), seen);
                    thread.context = None;
                    s.store.save();
                }
                let source = meta.id.clone();
                let task = cx.spawn(async move |this, cx| {
                    while let Some(event) = events.next().await {
                        let current = this.update(cx, |this, cx| {
                            if !this.s().sessions.get(&id).is_some_and(|session| session.id == source) { return false; }
                            this.apply_event(id, event, cx);
                            true
                        });
                        if !current.unwrap_or(false) {
                            break;
                        }
                    }
                });
                this.sm().sessions.insert(
                    id,
                    Session { id: meta.id.clone(), agent, machine, features: meta.features, _events: task },
                );
                Ok(meta.id)
            })
            .map_err(|_| "the app is closing".to_string())?
        })
    }

    pub fn dispatch_prompt(&mut self, id: u64, steer: bool, cx: &mut Cx<Self>) {
        // Its owner sends what waits there; steering is asked of it.
        let owner = self.s().remote_owner(id);
        if let Some(machine) = owner {
            if steer {
                ask_owner(machine, "threads.dispatch", serde_json::json!({ "id": id, "steer": true }));
            }
            return;
        }
        let mut s = self.sm();
        let running = s.running.contains(&id);
        if running && !(steer && s.can_steer(id)) {
            return;
        }
        // A message that starts a new session (a scheduled run's, so set):
        // the agent leaves the thread so far behind, which stays shown.
        let Some(pending) = s.pending_prompts.get(&id).and_then(VecDeque::front) else { return };
        if !matches!(pending.state, PromptState::Waiting) {
            return;
        }
        let fresh = !running && pending.message.fresh;
        if fresh && s.has_running_task(id) {
            return;
        }
        let changed_settings = !running && s.sync_private_topic(id);
        let context = match s.thread(id) {
            Some(thread) if !fresh && !running => thread.handoff_context().unwrap_or_default(),
            Some(_) => String::new(),
            None => return,
        };
        let machine = s.thread(id).and_then(|t| t.machine.clone());
        let session = s.live_agl_session(id).filter(|_| !fresh).map(|s| s.id.clone());
        // Reopen the same named session and await its configuration before
        // sending. A failed reopen must take that path again on retry.
        if changed_settings && !fresh {
            s.sessions.remove(&id);
        }
        // A new session here learns about the other devices and built-in
        // scheduled tasks.
        let briefing = if machine.is_none() && session.is_none() && !running {
            // The command reaches Codey on a device, which a server has not.
            let names: Vec<String> = s.hosts().iter().filter(|h| !h.ssh).map(|h| h.name.clone()).collect();
            let devices = crate::device_cli::briefing(id, &names).unwrap_or_default();
            let protocol = s
                .thread(id)
                .and_then(|t| agl_bridge::agent_protocol(&t.agent));
            let has_mcp = protocol.is_some_and(crate::agent_cli::supports_auto_inject);
            let is_claude = protocol == Some(agl::agents::Protocol::Claude);
            let is_codex = protocol == Some(agl::agents::Protocol::Codex);
            let tasks = crate::agent_cli::tasks_briefing(id, has_mcp).unwrap_or_default();
            let automation = crate::agent_cli::automation_briefing(id, is_claude, is_codex).unwrap_or_default();
            let from_name = s
                .thread(id)
                .and_then(|t| {
                    t.bot
                        .as_deref()
                        .and_then(|bid| s.store.bot(bid).map(|b| b.name.clone()))
                        .or_else(|| Some(t.agent.clone()))
                })
                .unwrap_or_else(|| "agent".to_string());
            let peers = crate::agent_cli::peers_briefing(id, &from_name, has_mcp).unwrap_or_default();
            // Only inject Generative UI card instructions for interactive desktop
            // 1:1 threads — never for headless server mode, IM-bridged bot/group
            // chats, peer `codey ask` calls, or scheduled tasks.
            let supports_ui_cards = cfg!(feature = "app")
                && s.thread(id).is_some_and(|t| {
                    t.bot.is_none()
                        && t.member_of.is_none()
                        && t.group.is_none()
                        && t.task.is_none()
                });
            let ui_cards = if supports_ui_cards {
                crate::agent_cli::ui_cards_briefing()
            } else {
                String::new()
            };
            devices + &tasks + &peers + &automation + &ui_cards
        } else {
            String::new()
        };
        // A bot's session starts with who it is.
        let persona = match s.thread(id).and_then(|t| Some((t.bot.as_deref()?, t.member_of))) {
            Some((bot, member_of)) if session.is_none() && !running => {
                // In a group's chat, the group's rules and what it remembers too.
                let group = member_of.and_then(|m| s.thread(m)).filter(|t| t.is_group_chat()).and_then(|t| s.store.group_of(t));
                let group = group.map(|g| (g.rules.clone(), bots::read_memory_at(&bots::group_memory_path(&g.id))));
                let setting = match &group {
                    Some((rules, memory)) => bots::Setting::Group { rules, memory },
                    None => bots::Setting::Private,
                };
                s.store.bot(bot).map(|b| bots::persona(b, &bots::read_memory(&b.id), setting)).unwrap_or_default()
            }
            _ => String::new(),
        };
        let pending = s.pending_prompts.get_mut(&id).and_then(VecDeque::front_mut).expect("waiting prompt checked above");
        let turn_id = pending.turn_id.clone();
        let mut message = pending.message.clone();
        let prefix = briefing + &persona + &context;
        pending.state = PromptState::Sending;
        drop(s);
        let open = session.filter(|_| !changed_settings).map_or_else(|| self.open_session(id, fresh.then(|| turn_id.clone()), cx), |session| Task::ready(Ok(session)));
        let mode = if running { "steer" } else { "queue" };
        cx.spawn(async move |this, cx| {
            // Ensure every attachment lives on the device where the agent runs.
            let uploaded = if !message.images.is_empty()
                && (machine.is_some() || !message.attachment_machines.is_empty())
            {
                resolve_attachments_for_target(
                    machine.as_deref(),
                    &message.images,
                    &message.attachment_machines,
                )
                .await
                .map(|paths| {
                    message.images = paths;
                    message.attachment_machines.clear();
                })
            } else {
                Ok(())
            };
            let result = match (uploaded, open.await) {
                (Err(err), _) | (_, Err(err)) => Err(err),
                (Ok(()), Ok(session_id)) => agl_bridge::backend(machine.as_deref())
                    .prompt(&session_id, &turn_id, prefix + &message.prompt(), mode)
                    .await
                    .map_err(|err| format!("{err:#}")),
            };
            if let Err(err) = result {
                this.update(cx, |this, cx| {
                    let release_project = {
                        let state = this.s();
                        !state.sessions.contains_key(&id)
                            && state.thread(id).is_some_and(|thread| {
                                thread.machine.is_none() && thread.worktree.is_none() && thread.project.is_some()
                            })
                    };
                    if release_project {
                        this.sm().release_shared_project(id);
                    }
                    if let Some(pending) = this.sm().pending_prompt_mut(id, &turn_id)
                        && matches!(pending.state, PromptState::Sending)
                    {
                        pending.state = PromptState::Failed(err.clone());
                    }
                    this.finish_task_run(&turn_id, Some(err.clone()), cx);
                    this.member_failed(id, &turn_id, err, cx);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }



    pub fn remove_pending_prompt(&mut self, id: u64, turn_id: &str, cx: &mut Cx<Self>) {
        let owner = self.s().remote_owner(id);
        if let Some(machine) = owner {
            let mut s = self.sm();
            let here = s.remote.outbox.get(&id).and_then(|o| o.iter().position(|p| p.turn_id == turn_id));
            match here {
                // Not there yet: it never goes.
                Some(ix) if !matches!(s.remote.outbox[&id][ix].state, PromptState::Sending) => {
                    let prompt = s.remote.outbox.get_mut(&id).unwrap().remove(ix);
                    delete_pasted_images(&prompt.message.images);
                    if s.remote.outbox.get(&id).is_some_and(Vec::is_empty) {
                        s.remote.outbox.remove(&id);
                    }
                    s.rebuild_pending(id);
                }
                Some(_) => {}
                None => ask_owner(machine, "threads.unqueue", serde_json::json!({ "id": id, "turn_id": turn_id })),
            }
            drop(s);
            cx.notify();
            return;
        }
        {
            let mut s = self.sm();
            let Some(prompts) = s.pending_prompts.get_mut(&id) else { return };
            let Some(index) = prompts.iter().position(|p| p.turn_id == turn_id && !p.is_submitted()) else { return };
            if let Some(prompt) = prompts.remove(index) {
                delete_pasted_images(&prompt.message.images);
            }
            if prompts.is_empty() {
                s.pending_prompts.remove(&id);
            }
        }
        self.finish_task_run(turn_id, Some(t("The message was removed before it was sent.").into()), cx);
        self.dispatch_prompt(id, false, cx);
        cx.notify();
    }

    pub fn retry_pending_prompt(&mut self, id: u64, turn_id: &str, cx: &mut Cx<Self>) {
        let owner = self.s().remote_owner(id);
        if let Some(machine) = owner {
            let failed_here = self.s().remote.outbox.get(&id).is_some_and(|o| {
                o.iter().any(|p| p.turn_id == turn_id && matches!(p.state, PromptState::Failed(_)))
            });
            if failed_here {
                self.send_remote(id, machine, turn_id.to_string(), cx);
            } else {
                ask_owner(machine, "threads.retry", serde_json::json!({ "id": id, "turn_id": turn_id }));
            }
            cx.notify();
            return;
        }
        let retry = match self.sm().pending_prompt_mut(id, turn_id) {
            Some(prompt) if matches!(prompt.state, PromptState::Failed(_)) => {
                prompt.state = PromptState::Waiting;
                true
            }
            _ => false,
        };
        if retry {
            self.dispatch_prompt(id, false, cx);
            cx.notify();
        }
    }

    pub fn stop(&mut self, id: u64, cx: &mut Cx<Self>) {
        let owner = self.s().remote_owner(id);
        if let Some(machine) = owner {
            ask_owner(machine, "threads.stop", serde_json::json!({ "id": id }));
            return;
        }
        if let Some(session) = self.s().sessions.get(&id) {
            agl_bridge::backend(session.machine.as_deref()).abort(&session.id);
        }
        cx.notify();
    }

    pub fn answer(&mut self, id: u64, request_id: String, decision: &str, cx: &mut Cx<Self>) {
        let owner = self.s().remote_owner(id);
        if let Some(machine) = owner {
            ask_owner(
                machine,
                "threads.answer",
                serde_json::json!({ "id": id, "request_id": request_id, "decision": decision }),
            );
            return;
        }
        if let Some(session) = self.s().sessions.get(&id) {
            agl_bridge::backend(session.machine.as_deref()).approve(session.id.clone(), request_id, decision.to_string());
        }
        cx.notify();
    }

    pub fn answer_question(
        &mut self,
        id: u64,
        request_id: String,
        answers: Option<HashMap<String, Vec<String>>>,
        cx: &mut Cx<Self>,
    ) {
        let owner = self.s().remote_owner(id);
        if let Some(machine) = owner {
            ask_owner(
                machine,
                "threads.answer_question",
                serde_json::json!({ "id": id, "request_id": request_id, "answers": answers }),
            );
            return;
        }
        if let Some(session) = self.s().sessions.get(&id) {
            agl_bridge::backend(session.machine.as_deref())
                .answer_question(session.id.clone(), request_id, answers);
        }
        cx.notify();
    }

}
