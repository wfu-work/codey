//! Inbound synchronization and agent event folding.

use super::*;

impl Engine {
    // ---- What arrives -------------------------------------------------------

    /// A thread another device wrote, deleted or has newer.
    pub fn apply_incoming(&mut self, incoming: crate::sync::Incoming, cx: &mut Cx<Self>) {
        use crate::sync::Incoming;
        match incoming {
            // An older Codey wrote back a thread that runs here.
            Incoming::Put(thread) => {
                let thread = *thread;
                let id = thread.id;
                let mut s = self.sm();
                // A turn under way here owns the thread until it ends. The
                // writer is shown the record again, not left believing it wrote.
                if thread.is_bot_space() || s.thread(id).is_some_and(Thread::is_bot_space) { return; }
                if s.is_busy(id) {
                    if let Some(here) = s.thread_mut(id) {
                        crate::sync::refused(here);
                    }
                    return;
                }
                let shown = s.is_shown(id);
                match s.thread_mut(id) {
                    // Another thread that happens to share the id: leave it.
                    Some(existing) if existing.machine.is_some() => return,
                    Some(existing) => {
                        let grew = thread.items.len() > existing.items.len();
                        *existing = thread;
                        if grew && !shown {
                            s.unread.insert(id);
                        }
                    }
                    None => s.store.threads.push(thread),
                }
                s.store.save();
                drop(s);
                cx.emit(HubEvent::ThreadChanged(id));
                cx.notify();
            }
            Incoming::PutWorkspace(ws) => {
                let mut s = self.sm();
                match s.store.workspaces.iter_mut().find(|w| w.id == ws.id) {
                    Some(existing) => *existing = ws,
                    None => s.store.workspaces.push(ws),
                }
                s.store.save();
                drop(s);
                cx.notify();
            }
            Incoming::Workspaces { machine, name, list } => {
                let mut s = self.sm();
                let mut changed = false;
                // The device says which workspaces are its own: one shown
                // under another id it went by (a direct link, the relay) is
                // the same workspace, reached now as `machine`.
                for ws in s.store.workspaces.iter_mut() {
                    if ws.device.as_deref().is_some_and(|d| d != machine && !crate::ssh::is_ssh(d))
                        && list.iter().any(|r| r.id == ws.id)
                    {
                        ws.device = Some(machine.clone());
                        ws.device_name = Some(name.clone());
                        changed = true;
                    }
                }
                for ws in s.store.workspaces.iter_mut().filter(|w| w.device.as_deref() == Some(machine.as_str())) {
                    if let Some(theirs) = list.iter().find(|r| r.id == ws.id)
                        && (&ws.title, &ws.icon, &ws.projects, &ws.project_names, &ws.project_icons, &ws.removed_projects)
                            != (&theirs.title, &theirs.icon, &theirs.projects, &theirs.project_names, &theirs.project_icons, &theirs.removed_projects)
                        {
                            ws.title = theirs.title.clone();
                            ws.icon = theirs.icon.clone();
                            ws.projects = theirs.projects.clone();
                            ws.project_names = theirs.project_names.clone();
                            ws.project_icons = theirs.project_icons.clone();
                            ws.removed_projects = theirs.removed_projects.clone();
                            changed = true;
                        }
                }
                // Every workspace of the device shows here, as it has them.
                for theirs in &list {
                    if !s.store.workspaces.iter().any(|w| w.id == theirs.id) {
                        let mut ws = theirs.clone();
                        ws.device = Some(machine.clone());
                        ws.device_name = Some(name.clone());
                        s.store.workspaces.push(ws);
                        changed = true;
                    }
                }
                // And one it no longer has goes (a device always keeps one,
                // so an empty list says nothing). The one an older Codey
                // offered for all its conversations is not on any list.
                let mut gone = false;
                if !list.is_empty() {
                    let before = s.store.workspaces.len();
                    s.store.workspaces.retain(|w| {
                        w.device.as_deref() != Some(machine.as_str())
                            || w.id.starts_with(crate::threads::LEGACY_WORKSPACE)
                            || list.iter().any(|r| r.id == w.id)
                    });
                    gone = s.store.workspaces.len() != before;
                    changed |= gone;
                }
                if changed {
                    s.store.ensure_workspaces(&remote::this_name());
                    s.store.save();
                    drop(s);
                    if gone {
                        // The windows showing one that went move on.
                        self.announce(HubEvent::WorkspacesChanged, cx);
                    }
                    cx.notify();
                }
            }
            Incoming::Bots { machine, bots, groups } => {
                let mut s = self.sm();
                let mut changed = false;
                // Reconcile route changes for bots and groups, mirroring workspaces.
                for bot in s.store.bots.iter_mut() {
                    if bot.device.as_deref().is_some_and(|d| d != machine && !crate::ssh::is_ssh(d))
                        && bots.iter().any(|r| r.id == bot.id)
                    {
                        bot.device = Some(machine.clone());
                        changed = true;
                    }
                }
                for mut theirs in bots.clone() {
                    theirs.device = Some(machine.clone());
                    match s.store.bots.iter_mut().find(|b| b.id == theirs.id) {
                        Some(existing) if existing.device.as_deref() == Some(machine.as_str()) => {
                            if *existing != theirs {
                                *existing = theirs;
                                changed = true;
                            }
                        }
                        Some(_) => {}
                        None => {
                            s.store.bots.push(theirs);
                            changed = true;
                        }
                    }
                }
                let bots_before = s.store.bots.len();
                s.store.bots.retain(|b| {
                    b.device.as_deref() != Some(machine.as_str())
                        || bots.iter().any(|r| r.id == b.id)
                });
                changed |= s.store.bots.len() != bots_before;

                for group in s.store.groups.iter_mut() {
                    if group.device.as_deref().is_some_and(|d| d != machine && !crate::ssh::is_ssh(d))
                        && groups.iter().any(|r| r.id == group.id)
                    {
                        group.device = Some(machine.clone());
                        changed = true;
                    }
                }
                for mut theirs in groups.clone() {
                    theirs.device = Some(machine.clone());
                    match s.store.groups.iter_mut().find(|g| g.id == theirs.id) {
                        Some(existing) if existing.device.as_deref() == Some(machine.as_str()) => {
                            if *existing != theirs {
                                *existing = theirs;
                                changed = true;
                            }
                        }
                        Some(_) => {}
                        None => {
                            s.store.groups.push(theirs);
                            changed = true;
                        }
                    }
                }
                let groups_before = s.store.groups.len();
                s.store.groups.retain(|g| {
                    g.device.as_deref() != Some(machine.as_str())
                        || groups.iter().any(|r| r.id == g.id)
                });
                changed |= s.store.groups.len() != groups_before;

                if changed {
                    drop(s);
                    cx.notify();
                }
            }
            Incoming::Tasks { machine, name, tasks } => {
                let mut s = self.sm();
                let mut changed = false;
                let machine_name = s.machine_name(&machine, Some(&name));
                // Reconcile route changes when a peer moves between direct link and relay.
                for task in s.store.tasks.iter_mut() {
                    if task.device.as_deref().is_some_and(|d| d != machine && !crate::ssh::is_ssh(d))
                        && tasks.iter().any(|r| r.id == task.id)
                    {
                        task.device = Some(machine.clone());
                        task.context.machine = Some(machine.clone());
                        task.context.machine_name = Some(machine_name.clone());
                        changed = true;
                    }
                }
                for mut theirs in tasks.clone() {
                    theirs.device = Some(machine.clone());
                    // Older remote Codey builds omit `context` in `tasks.list`;
                    // backfill from the mirrored target thread or bot when available.
                    if theirs.context.agent.is_empty() {
                        match &theirs.target {
                            Target::Thread(tid) => {
                                if let Some(thread) = s
                                    .store
                                    .threads
                                    .iter()
                                    .find(|t| t.id == *tid && t.machine.as_deref() == Some(machine.as_str()))
                                {
                                    theirs.context = tasks::RunContext::of_thread(thread);
                                }
                            }
                            Target::Bot(bid) => {
                                if let Some(bot) = s
                                    .store
                                    .bots
                                    .iter()
                                    .find(|b| b.id == *bid && b.device.as_deref() == Some(machine.as_str()))
                                {
                                    theirs.context = tasks::RunContext {
                                        project: bot.folder.clone(),
                                        workspace: bot.workspace.clone(),
                                        agent: bot.agent.clone(),
                                        access: bot.access.clone(),
                                        model: bot.model.clone(),
                                        effort: bot.effort.clone(),
                                        ..Default::default()
                                    };
                                }
                            }
                            _ => {}
                        }
                    }
                    theirs.context.machine = Some(machine.clone());
                    theirs.context.machine_name = Some(machine_name.clone());
                    match s.store.tasks.iter_mut().find(|t| t.id == theirs.id) {
                        Some(existing) if existing.device.as_deref() == Some(machine.as_str()) => {
                            if *existing != theirs {
                                *existing = theirs;
                                changed = true;
                            }
                        }
                        Some(_) => {}
                        None => {
                            s.store.tasks.push(theirs);
                            changed = true;
                        }
                    }
                }
                let before = s.store.tasks.len();
                s.store.tasks.retain(|t| {
                    t.device.as_deref() != Some(machine.as_str())
                        || tasks.iter().any(|r| r.id == t.id)
                });
                changed |= s.store.tasks.len() != before;
                if changed {
                    drop(s);
                    self.announce(HubEvent::TasksChanged, cx);
                    cx.notify();
                }
            }
            Incoming::DeleteWorkspace(id) => {
                let here = self.s().store.workspaces.iter().any(|w| w.id == id && w.device.is_none());
                if here {
                    self.delete_workspace(&id, cx);
                }
            }
            Incoming::Delete(id) => {
                let here = self.s().store.threads.iter().any(|t| t.id == id && t.machine.is_none() && t.member_of.is_none());
                if here {
                    self.remove_thread(id, false, cx);
                }
            }
            Incoming::Command { method, params, reply } => {
                let result = self.command(&method, params, cx);
                let _ = reply.send(result);
            }
            Incoming::Live(live::Arrived::Update { machine, update }) => self.apply_update(machine, *update, cx),
            Incoming::Live(live::Arrived::Listed { machine, listed }) => self.apply_listed(machine, listed, cx),
            Incoming::Live(live::Arrived::FetchFailed { machine, id, error }) => self.apply_fetch_failed(machine, id, error, cx),
            Incoming::Live(live::Arrived::Away { machine }) => self.unload_machine(&machine, cx),
            Incoming::MoveToServer { machine } => self.move_to_server(machine, cx),
        }
    }

    pub fn apply_event(&mut self, id: u64, event: AgentEvent, cx: &mut Cx<Self>) {
        let mut s = self.sm();
        let mut sent = None;
        let mut foreign = None;
        let mut idle = false;
        let mut task_done = None;
        let mut finished_work = None;
        match &event {
            AgentEvent::Status { status } => {
                // starting, running and waiting (on an approval) are all busy.
                idle = matches!(status.as_str(), "idle" | "suspended" | "closed");
                if idle {
                    if s.running.remove(&id) && !s.is_busy(id) && !s.is_shown(id) {
                        s.unread.insert(id);
                    }
                    if status == "closed" {
                        s.member_turns.remove(&id);
                        s.sessions.remove(&id);
                        s.foreign_prompts.remove(&id);
                        s.release_shared_project(id);
                    }
                } else {
                    s.running.insert(id);
                }
            }
            AgentEvent::UserMessage { turn_id, text } if !s.is_own_turn(id, turn_id) => {
                // Another device's (or the phone's) message in this session.
                s.foreign_prompts.entry(id).or_default().insert(turn_id.clone(), UserMessage::from_prompt(text));
            }
            AgentEvent::UserMessage { turn_id, .. } | AgentEvent::Queued { turn_id, .. } => {
                let queued = matches!(event, AgentEvent::Queued { .. });
                if let Some(pending) = s.pending_prompt_mut(id, turn_id) {
                    pending.state = PromptState::Accepted { queued };
                }
            }
            AgentEvent::TurnStarted { turn_id } => {
                s.running.insert(id);
                sent = s.take_pending_prompt(id, turn_id);
                if sent.is_none() {
                    foreign = s.take_foreign_prompt(id, turn_id);
                }
                if (sent.is_some() || foreign.is_some())
                    && let Some(start) = s.thread(id).filter(|t| t.member_of.is_some()).map(|t| t.items.len())
                {
                    s.member_turns.insert(id, (turn_id.clone(), start));
                }
            }
            AgentEvent::Steered { turn_id, .. } => {
                sent = s.take_pending_prompt(id, turn_id);
                if sent.is_none() {
                    foreign = s.take_foreign_prompt(id, turn_id);
                }
            }
            AgentEvent::TurnEnded { turn_id, error, .. } => {
                // A message that never got a turn of its own (dropped from the queue).
                s.take_foreign_prompt(id, turn_id);
                s.record_end(id, turn_id, error.clone());
                if let Some(pending) = s.pending_prompt_mut(id, turn_id) {
                    // The agent could not launch this turn. Keep the message
                    // and its attachments available for retry.
                    let error = error.clone().unwrap_or_else(|| t("The turn did not start").into());
                    pending.state = PromptState::Failed(error.clone());
                    drop(s);
                    self.finish_task_run(turn_id, Some(error.clone()), cx);
                    self.member_failed(id, turn_id, error, cx);
                    cx.notify();
                    return;
                }
                if s.thread(id).is_some_and(|t| t.member_of.is_some()) {
                    if !s.member_turns.get(&id).is_some_and(|(active, _)| active == turn_id) {
                        return;
                    }
                    finished_work = s.member_turns.remove(&id).map(|(_, start)| start);
                }
                task_done = Some((turn_id.clone(), error.clone()));
            }
            AgentEvent::Retrying { message } => {
                s.notes.insert(id, tf("Retrying… {message}", &[("message", message.clone())]));
            }
            AgentEvent::Heartbeat { stalled: true, idle_ms, .. } => {
                s.notes.insert(id, tf("No output for {n}s", &[("n", (idle_ms / 1000).to_string())]));
            }
            AgentEvent::TextDelta { .. }
            | AgentEvent::Reasoning { .. }
            | AgentEvent::ToolStart { .. }
            | AgentEvent::ToolEnd { .. } => {
                s.notes.remove(&id);
            }
            AgentEvent::Tasks { tasks } => {
                // One that ended while nobody looked: the thread has news.
                let before = s.scheduler.tasks.get(&id).map(|t| t.iter().filter(|t| t.running()).count()).unwrap_or(0);
                let after = tasks.iter().filter(|t| t.running()).count();
                if after < before && !s.is_shown(id) {
                    s.unread.insert(id);
                }
                s.scheduler.tasks.insert(id, tasks.clone());
                if before > 0 && after == 0 && !s.running.contains(&id) {
                    idle = true;
                }
            }
            _ => {}
        }
        let turn_ended = matches!(event, AgentEvent::TurnEnded { .. });

        let Some(thread) = s.thread_mut(id) else {
            return;
        };
        let sent_message = sent.is_some() || foreign.is_some();
        if let Some(pending) = sent {
            if thread.worktree.is_none() {
                thread.start_branch = None;
            }
            thread.items.push(ChatItem::User(pending.message));
        }
        if let Some(message) = foreign {
            thread.items.push(ChatItem::User(message));
        }
        thread.apply(event);
        if sent_message || turn_ended {
            s.store.save();
        }
        if turn_ended {
            s.notes.remove(&id);
        }
        drop(s);
        if let Some((turn_id, error)) = task_done {
            self.finish_task_run(&turn_id, error, cx);
        }
        if turn_ended {
            if let Some(start) = finished_work {
                self.bot_turn_ended(id, Some(start));
                self.member_turn_ended(id, start, cx);
            } else if self.s().thread(id).is_some_and(|t| t.member_of.is_none() && t.bot.is_some()) {
                self.bot_turn_ended(id, None);
            }
            cx.emit(HubEvent::TurnFinished);
        }
        if idle {
            self.dispatch_prompt(id, false, cx);
        }
        cx.emit(HubEvent::ThreadChanged(id));
        cx.notify();
    }
}

