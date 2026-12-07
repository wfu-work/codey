//! Scheduled task CRUD, dispatch and run bookkeeping.

use super::*;

impl Engine {
    // ---- Scheduled tasks ----------------------------------------------------

    /// Add a task, or replace the one with its id. Its next run is worked
    /// out again unless neither its schedule nor its switch changed.
    pub fn save_task(&mut self, mut task: ScheduledTask, cx: &mut Cx<Self>) {
        let remote_device = task.device.clone().or_else(|| {
            (!crate::threads::kept_here(task.context.machine.as_deref()))
                .then(|| task.context.machine.clone())
                .flatten()
        });
        if let Some(machine) = remote_device {
            let (exists, name) = {
                let mut s = self.sm();
                let name = s.machine_name(&machine, task.context.machine_name.as_deref());
                let existing = s
                    .store
                    .tasks
                    .iter()
                    .position(|t| t.id == task.id && t.device.as_deref() == Some(machine.as_str()));
                task.device = Some(machine.clone());
                task.context.machine = Some(machine.clone());
                task.context.machine_name = Some(name.clone());
                if let Some(ix) = existing {
                    let unchanged = s.store.tasks[ix].schedule == task.schedule
                        && s.store.tasks[ix].enabled == task.enabled;
                    if !unchanged {
                        task.reschedule(chrono::Local::now().timestamp());
                    }
                    s.store.tasks[ix] = task.clone();
                }
                (existing.is_some(), name)
            };
            if exists {
                self.announce(HubEvent::TasksChanged, cx);
            }
            let (method, params) = if exists {
                (
                    "tasks.update",
                    serde_json::json!({
                        "id": task.id,
                        "title": task.title,
                        "prompt": task.prompt,
                        "schedule": task.schedule,
                        "target": task.target,
                        "enabled": task.enabled,
                        "fresh": task.fresh,
                        "missed": task.missed,
                    }),
                )
            } else {
                (
                    "tasks.create",
                    serde_json::json!({
                        "title": task.title,
                        "prompt": task.prompt,
                        "schedule": task.schedule,
                        "target": task.target,
                        "enabled": task.enabled,
                        "fresh": task.fresh,
                        "missed": task.missed,
                        "project": task.context.project,
                        "workspace": task.context.workspace,
                        "agent": task.context.agent,
                        "access": task.context.access,
                        "model": task.context.model,
                        "effort": task.context.effort,
                    }),
                )
            };
            Self::call_remote_task(machine, name, method, params);
            return;
        }
        {
            let mut s = self.sm();
            let existing = s.store.tasks.iter().position(|t| t.id == task.id && t.device.is_none());
            let unchanged = existing
                .map(|ix| &s.store.tasks[ix])
                .is_some_and(|old| old.schedule == task.schedule && old.enabled == task.enabled);
            if !unchanged {
                task.reschedule(chrono::Local::now().timestamp());
            }
            match existing {
                Some(ix) => s.store.tasks[ix] = task,
                None => s.store.tasks.push(task),
            }
            s.store.save();
        }
        self.announce(HubEvent::TasksChanged, cx);
    }

    pub fn delete_task(&mut self, id: &str, cx: &mut Cx<Self>) {
        let remote = {
            let mut s = self.sm();
            let remote = s
                .store
                .tasks
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| {
                    t.device
                        .clone()
                        .map(|m| (m.clone(), s.machine_name(&m, t.context.machine_name.as_deref())))
                });
            s.store.tasks.retain(|task| task.id != id);
            if remote.is_none() {
                s.scheduler.task_runs.retain(|_, run| run.0 != id);
                // Its runs' records go with its row.
                s.scheduler.task_rows.remove(id);
                s.store.save();
            }
            remote
        };
        if let Some((machine, name)) = remote {
            Self::call_remote_task(machine, name, "tasks.delete", serde_json::json!({ "id": id }));
        }
        self.announce(HubEvent::TasksChanged, cx);
    }

    /// Pause a task or let it run again, from now.
    pub fn set_task_enabled(&mut self, id: &str, enabled: bool, cx: &mut Cx<Self>) {
        let remote = {
            let mut s = self.sm();
            let remote = s
                .store
                .tasks
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| {
                    t.device
                        .clone()
                        .map(|m| (m.clone(), s.machine_name(&m, t.context.machine_name.as_deref())))
                });
            let Some(task) = s.store.tasks.iter_mut().find(|task| task.id == id) else { return };
            task.enabled = enabled;
            task.reschedule(chrono::Local::now().timestamp());
            if remote.is_none() {
                s.store.save();
            }
            remote
        };
        if let Some((machine, name)) = remote {
            Self::call_remote_task(
                machine,
                name,
                "tasks.update",
                serde_json::json!({ "id": id, "enabled": enabled }),
            );
        }
        self.announce(HubEvent::TasksChanged, cx);
    }

    /// Run a task now, whatever its schedule says; that stays as it is.
    pub fn run_task_now(&mut self, id: &str, cx: &mut Cx<Self>) {
        let remote = {
            let mut s = self.sm();
            let remote = s
                .store
                .tasks
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| {
                    t.device
                        .clone()
                        .map(|m| (m.clone(), s.machine_name(&m, t.context.machine_name.as_deref())))
                });
            if remote.is_some()
                && let Some(task) = s.store.tasks.iter_mut().find(|task| task.id == id)
            {
                task.last_status = RunStatus::Running;
            }
            remote
        };
        if let Some((machine, name)) = remote {
            self.announce(HubEvent::TasksChanged, cx);
            Self::call_remote_task(machine, name, "tasks.run", serde_json::json!({ "id": id }));
            return;
        }
        self.start_task_run(id, None, cx);
    }

    pub fn call_remote_task(machine: String, name: String, method: &'static str, params: serde_json::Value) {
        agl_bridge::runtime().spawn(async move {
            let backend = agl_bridge::backend_for(Some(&machine), crate::sync::SERVICE);
            if let Err(err) = backend.call(method, params).await {
                eprintln!("codey: remote {method} on {machine}: {err:#}");
            }
            crate::sync::refresh_tasks(machine, name);
        });
    }

    /// Handle `tasks.list|create|update|delete|run` from the CLI, MCP, or another device.
    pub fn task_command(&mut self, method: &str, params: serde_json::Value, cx: &mut Cx<Self>) -> Result<serde_json::Value, String> {
        let thread_id = params["thread"].as_u64();
        let check_writable = |s: &Shared| -> Result<(), String> {
            if let Some(tid) = thread_id
                && s.thread(tid).is_some_and(|t| crate::threads::access_is_read_only(&t.access))
            {
                return Err("this thread is read only".into());
            }
            Ok(())
        };
        match method {
            "tasks.list" => {
                let all = params["all"].as_bool().unwrap_or(false);
                let s = self.s();
                let scope = thread_id.and_then(|tid| {
                    let t = s.thread(tid)?;
                    t.member_of.and_then(|parent| s.thread(parent)).or(Some(t))
                });
                let list: Vec<serde_json::Value> = s
                    .store
                    .tasks
                    .iter()
                    .filter(|task| task.device.is_none() && (all || scope.is_none_or(|t| task.concerns(t))))
                    .map(ScheduledTask::view)
                    .collect();
                Ok(serde_json::Value::Array(list))
            }
            "tasks.create" => {
                let (task, id) = {
                    let s = self.s();
                    check_writable(&s)?;
                    let title = params["title"]
                        .as_str()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .ok_or("title is required")?
                        .to_string();
                    let prompt = params["prompt"]
                        .as_str()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .ok_or("prompt is required")?
                        .to_string();
                    let schedule = parse_schedule_param(&params, None)?;
                    let explicit_target = if params.get("target").is_some_and(|v| !v.is_null()) {
                        Some(serde_json::from_value::<Target>(params["target"].clone()).map_err(|e| format!("invalid target: {e}"))?)
                    } else {
                        None
                    };
                    let (target, owner, context) = resolve_task_binding(&s, thread_id, explicit_target, &params)?;
                    let mut task = ScheduledTask::new(title, prompt, schedule, target, context);
                    task.owner = owner;
                    if let Some(enabled) = params["enabled"].as_bool() {
                        task.enabled = enabled;
                        task.reschedule(chrono::Local::now().timestamp());
                    }
                    if let Some(fresh) = params["fresh"].as_bool() {
                        task.fresh = fresh;
                    }
                    if let Some(missed) = params.get("missed").filter(|v| !v.is_null()) {
                        task.missed = serde_json::from_value(missed.clone()).map_err(|e| format!("invalid missed policy: {e}"))?;
                    }
                    let id = task.id.clone();
                    (task, id)
                };
                self.save_task(task, cx);
                let saved = self
                    .s()
                    .store
                    .tasks
                    .iter()
                    .find(|t| t.id == id)
                    .map(ScheduledTask::view)
                    .ok_or("failed to save scheduled task")?;
                Ok(saved)
            }
            "tasks.update" => {
                let id = params["id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .ok_or("id is required")?
                    .to_string();
                let mut task = {
                    let s = self.s();
                    check_writable(&s)?;
                    s.store
                        .tasks
                        .iter()
                        .find(|t| t.id == id && t.device.is_none())
                        .cloned()
                        .ok_or_else(|| format!("scheduled task {id} not found"))?
                };
                if let Some(target) = params.get("target").filter(|v| !v.is_null()) {
                    let target: Target = serde_json::from_value(target.clone())
                        .map_err(|e| format!("invalid target: {e}"))?;
                    task.target = target;
                }
                if let Some(title) = params.get("title").filter(|v| !v.is_null()) {
                    let title = title
                        .as_str()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .ok_or("title cannot be empty")?;
                    task.title = title.to_string();
                }
                if let Some(prompt) = params.get("prompt").filter(|v| !v.is_null()) {
                    let prompt = prompt
                        .as_str()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .ok_or("prompt cannot be empty")?;
                    task.prompt = prompt.to_string();
                }
                let has_schedule_change = ["schedule", "schedule_kind", "kind", "schedule_expr", "expr", "timezone"]
                    .iter()
                    .any(|k| params.get(*k).is_some_and(|v| !v.is_null()));
                if has_schedule_change {
                    let new_schedule = parse_schedule_param(&params, Some(&task.schedule))?;
                    if new_schedule.kind != task.schedule.kind && params.get("missed").is_none_or(serde_json::Value::is_null) {
                        task.missed = tasks::Missed::default_for(&new_schedule);
                    }
                    task.schedule = new_schedule;
                }
                if let Some(enabled) = params["enabled"].as_bool() {
                    task.enabled = enabled;
                }
                if let Some(fresh) = params["fresh"].as_bool() {
                    task.fresh = fresh;
                }
                if let Some(missed) = params.get("missed").filter(|v| !v.is_null()) {
                    task.missed = serde_json::from_value(missed.clone()).map_err(|e| format!("invalid missed policy: {e}"))?;
                }
                self.save_task(task, cx);
                let saved = self
                    .s()
                    .store
                    .tasks
                    .iter()
                    .find(|t| t.id == id)
                    .map(ScheduledTask::view)
                    .ok_or_else(|| format!("scheduled task {id} not found"))?;
                Ok(saved)
            }
            "tasks.delete" => {
                let id = params["id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .ok_or("id is required")?
                    .to_string();
                {
                    let s = self.s();
                    check_writable(&s)?;
                    if !s.store.tasks.iter().any(|t| t.id == id && t.device.is_none()) {
                        return Err(format!("scheduled task {id} not found"));
                    }
                }
                self.delete_task(&id, cx);
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
            "tasks.run" => {
                let id = params["id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .ok_or("id is required")?
                    .to_string();
                {
                    let s = self.s();
                    check_writable(&s)?;
                    let Some(task) = s.store.tasks.iter().find(|t| t.id == id && t.device.is_none()) else {
                        return Err(format!("scheduled task {id} not found"));
                    };
                    if task.last_status == RunStatus::Running {
                        return Err(format!("scheduled task {id} is already running"));
                    }
                }
                self.run_task_now(&id, cx);
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
            other => Err(format!("unknown task method {other}")),
        }
    }

    /// Start every task whose time has come.
    pub fn run_due_tasks(&mut self, cx: &mut Cx<Self>) {
        // Hold off starting new scheduled tasks while draining for an upgrade;
        // the incoming service picks them up immediately after restarting.
        if crate::desktop_core::is_draining_for_upgrade() {
            return;
        }
        let now = chrono::Local::now();
        let mut to_run = Vec::new();
        let mut changed = false;
        let reloaded;
        {
            let mut s = self.sm();
            // Another Codey on this database may have changed or run them.
            reloaded = s.store.reload_tasks();
            let mut timed_out = Vec::new();
            let mut missed = Vec::new();
            for task in s.store.tasks.iter_mut().filter(|task| task.device.is_none()) {
                if task.last_status == RunStatus::Running
                    && task.last_run_at.is_some_and(|at| now.timestamp() - at > TASK_RUN_TIMEOUT_SECS)
                {
                    task.last_status = RunStatus::Failed;
                    task.last_error = Some(t("The run did not finish within a day.").into());
                    timed_out.push(task.id.clone());
                    changed = true;
                }
                match tasks::due(task, now.timestamp()) {
                    tasks::Due::Run => to_run.push((task.id.clone(), task.next_run_at.unwrap_or_default())),
                    tasks::Due::Missed => {
                        missed.push((task.id.clone(), task.next_run_at.unwrap_or_default()));
                        task.last_status = RunStatus::Missed;
                        task.last_error = Some(t("Codey was not running at the scheduled time.").into());
                        task.reschedule(now.timestamp());
                        changed = true;
                    }
                    tasks::Due::No => {}
                }
            }
            s.scheduler.task_runs.retain(|_, run| !timed_out.contains(&run.0));
            for id in &timed_out {
                s.close_task_row(id);
            }
            for (id, due_at) in missed {
                s.store.record_missed_run(&id, due_at, t("Codey was not running at the scheduled time."));
            }
            if changed {
                s.store.save();
            }
        }
        if changed || reloaded {
            self.announce(HubEvent::TasksChanged, cx);
        }
        for (id, due_at) in to_run {
            self.start_task_run(&id, Some(due_at), cx);
        }
    }

    /// Send a task's prompt. `due_at`: this is the run its schedule called
    /// for at that time, so the next one is set; `None` is a run by hand.
    pub fn start_task_run(&mut self, task_id: &str, due_at: Option<i64>, cx: &mut Cx<Self>) {
        let now = chrono::Local::now();
        let scheduled = due_at.is_some();
        let task = {
            let mut s = self.sm();
            if !s.store.tasks.iter().any(|task| task.id == task_id && task.last_status != RunStatus::Running) {
                return;
            }
            let row = s.store.begin_task_run(task_id, due_at);
            let Some(task) = s.store.tasks.iter_mut().find(|task| task.id == task_id) else { return };
            let Ok(row) = row else {
                // Another Codey on this database started this run; wait for the next.
                task.reschedule(now.timestamp());
                s.store.save();
                drop(s);
                self.announce(HubEvent::TasksChanged, cx);
                return;
            };
            task.last_status = RunStatus::Running;
            task.last_error = None;
            task.last_run_at = Some(now.timestamp());
            task.run_count += 1;
            if scheduled {
                if task.schedule.kind == tasks::Kind::At {
                    task.enabled = false;
                }
                task.reschedule(now.timestamp());
            }
            let task = task.clone();
            if let Some(row) = row {
                s.scheduler.task_rows.insert(task.id.clone(), row);
            }
            s.store.save();
            task
        };
        self.announce(HubEvent::TasksChanged, cx);
        match task.target.clone() {
            Target::Thread(id) => {
                let problem = match self.s().thread(id) {
                    None => Some(t("The thread it continues was deleted.")),
                    Some(thread) if thread.settled => Some(t("The thread it continues is archived. Unarchive it to let the task run.")),
                    Some(_) => None,
                };
                match problem {
                    Some(problem) => self.fail_task(&task.id, problem.into(), cx),
                    None => self.send_task_prompt(&task, id, cx),
                }
            }
            Target::Bot(bot) => {
                // Its one chat, made if it has none yet.
                let chat = if self.s().store.bot(&bot).is_some_and(|b| b.device.is_none()) { self.bot_chat(&bot, cx) } else { None };
                match chat {
                    None => self.fail_task(&task.id, t("The bot it talks to was deleted.").into(), cx),
                    Some(chat) => {
                        if task.fresh
                            && let Some(group) = self.sm().thread_mut(chat).and_then(|t| t.group.as_mut())
                        {
                            group.new_topic = true;
                        }
                        self.send_task_to_chat(&task, chat, cx);
                    }
                }
            }
            Target::Group(group) => {
                let chat = self
                    .s()
                    .store
                    .threads
                    .iter()
                    .find(|t| t.machine.is_none() && t.is_group_chat() && t.group.as_ref().and_then(|c| c.group.as_deref()) == Some(group.as_str()))
                    .map(|t| t.id);
                match chat {
                    None => self.fail_task(&task.id, t("The group it talks to was deleted.").into(), cx),
                    Some(chat) => self.send_task_to_chat(&task, chat, cx),
                }
            }
            Target::NewThread => {
                let context = &task.context;
                // Going on in a worktree picked needs nothing made.
                let Some(project) = context.project.clone().filter(|_| context.worktree && context.reuse_worktree.is_none()) else {
                    self.start_task_thread(&task, None, cx);
                    return;
                };
                // A worktree is named and placed by the project's repository.
                let machine = context.machine.clone();
                cx.spawn(async move |this, cx| {
                    let git = match machine.as_deref() {
                        Some(machine) => agl_bridge::backend_for(Some(machine), crate::sync::SERVICE)
                            .call("git.project", serde_json::json!({ "path": project }))
                            .await
                            .map_err(|err| format!("{err:#}"))
                            .map(|reply| serde_json::from_value::<Option<git::ProjectGit>>(reply).ok().flatten()),
                        None => Ok(rt::blocking(move || git::ProjectGit::read(&project)).await),
                    };
                    this.update(cx, |this, cx| match git {
                        Ok(Some(git)) => this.start_task_thread(&task, Some(git), cx),
                        Ok(None) => this.fail_task(&task.id, t("The project is not a Git repository, so no worktree could be made.").into(), cx),
                        Err(err) => this.fail_task(&task.id, err, cx),
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    /// Start a thread for one run of `task`, as the composer would.
    pub fn start_task_thread(&mut self, task: &ScheduledTask, git: Option<git::ProjectGit>, cx: &mut Cx<Self>) {
        let context = &task.context;
        let mut thread = Thread::new(context.project.clone(), context.agent.clone(), context.access.clone());
        let id = {
            let mut s = self.sm();
            while s.thread(thread.id).is_some() {
                thread.id += 1;
            }
            thread.machine_name = context.machine.as_deref().map(|machine| s.machine_name(machine, context.machine_name.as_deref()));
            thread.machine = context.machine.clone();
            // A workspace deleted since leaves the thread in its device's first.
            thread.workspace = context.workspace.clone().filter(|id| s.store.workspaces.iter().any(|w| &w.id == id));
            thread.model = context.model.clone();
            thread.effort = context.effort.clone();
            thread.title = task.title.chars().take(60).collect();
            thread.task = Some(task.id.clone());
            if let Some(worktree) = &context.reuse_worktree {
                thread.worktree = Some(worktree.clone());
            } else {
                if let Some(git) = &git {
                    thread.worktree = Some(Worktree::from_project(git, thread.id, &thread.title));
                }
                thread.start_branch = context.start_branch.clone();
            }
            let id = thread.id;
            s.store.threads.insert(0, thread);
            id
        };
        self.send_task_prompt(task, id, cx);
    }

    pub fn send_task_prompt(&mut self, task: &ScheduledTask, thread: u64, cx: &mut Cx<Self>) {
        // Marked as the task's; a run of a task that starts afresh, in the
        // thread it continues, starts a new session there.
        let fresh = task.fresh && task.target == Target::Thread(thread);
        let message = UserMessage { text: task.prompt.clone(), task: Some(task.id.clone()), fresh, ..Default::default() };
        let turn_id = self.enqueue(thread, message, cx);
        {
            let mut s = self.sm();
            s.scheduler.task_runs.insert(turn_id, (task.id.clone(), thread));
            if let Some(task) = s.store.tasks.iter_mut().find(|t| t.id == task.id) {
                task.last_thread = Some(thread);
            }
            s.store.save();
        }
        self.announce(HubEvent::TasksChanged, cx);
        cx.emit(HubEvent::ThreadChanged(thread));
    }

    /// Send a task's prompt into chat `chat`, a bot's or a group's, as the
    /// user would: the run ends when the first bot asked has answered.
    pub fn send_task_to_chat(&mut self, task: &ScheduledTask, chat: u64, cx: &mut Cx<Self>) {
        let message = UserMessage { text: task.prompt.clone(), task: Some(task.id.clone()), ..Default::default() };
        let turns = self.send_to_group(chat, message, cx);
        if turns.is_empty() {
            self.fail_task(&task.id, t("No bot in the chat could answer.").into(), cx);
            return;
        }
        {
            let mut s = self.sm();
            for turn in turns {
                s.scheduler.task_runs.insert(turn, (task.id.clone(), chat));
            }
            if let Some(task) = s.store.tasks.iter_mut().find(|t| t.id == task.id) {
                task.last_thread = Some(chat);
            }
            s.store.save();
        }
        self.announce(HubEvent::TasksChanged, cx);
    }

    /// A run that never reached an agent.
    pub fn fail_task(&mut self, task_id: &str, error: String, cx: &mut Cx<Self>) {
        {
            let mut s = self.sm();
            let Some(task) = s.store.tasks.iter_mut().find(|task| task.id == task_id) else { return };
            task.last_status = RunStatus::Failed;
            task.last_error = Some(error);
            s.close_task_row(task_id);
            s.store.save();
        }
        self.announce(HubEvent::TasksChanged, cx);
    }

    /// Turn `turn_id` ended; when a task was waiting on it, record how.
    pub fn finish_task_run(&mut self, turn_id: &str, error: Option<String>, cx: &mut Cx<Self>) {
        {
            let mut s = self.sm();
            let Some((task_id, _)) = s.scheduler.task_runs.remove(turn_id) else { return };
            // One answer ends a run sent to several bots.
            s.scheduler.task_runs.retain(|_, run| run.0 != task_id);
            let Some(task) = s.store.tasks.iter_mut().find(|task| task.id == task_id) else { return };
            task.last_status = if error.is_some() { RunStatus::Failed } else { RunStatus::Succeeded };
            task.last_error = error;
            s.close_task_row(&task_id);
            s.store.save();
        }
        self.announce(HubEvent::TasksChanged, cx);
    }

}

pub fn parse_schedule_param(
    params: &serde_json::Value,
    existing: Option<&tasks::Schedule>,
) -> Result<tasks::Schedule, String> {
    let source = params.get("schedule").filter(|v| v.is_object()).unwrap_or(params);
    let kind = match source.get("schedule_kind").or_else(|| source.get("kind")).and_then(serde_json::Value::as_str) {
        Some("every") => tasks::Kind::Every,
        Some("cron") => tasks::Kind::Cron,
        Some("at") => tasks::Kind::At,
        Some(other) => return Err(format!("invalid schedule kind '{other}' (expected every, cron, or at)")),
        None => existing.map(|s| s.kind).ok_or("schedule kind is required (every, cron, or at)")?,
    };
    let expr = source
        .get("schedule_expr")
        .or_else(|| source.get("expr"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| existing.map(|s| s.expr.as_str()))
        .ok_or("schedule expression is required")?;
    let timezone = source
        .get("timezone")
        .and_then(serde_json::Value::as_str)
        .or_else(|| existing.filter(|s| s.kind == kind && !s.timezone.is_empty()).map(|s| s.timezone.as_str()));
    tasks::Schedule::parse(kind, expr, timezone)
}

pub fn new_thread_task_context(s: &Shared, thread: Option<&Thread>, params: &serde_json::Value) -> tasks::RunContext {
    let text = |key: &str| params[key].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let default_agent = thread
        .map(|t| t.agent.clone())
        .filter(|a| !a.is_empty())
        .or_else(|| s.store.enabled_agents.first().cloned())
        .unwrap_or_else(|| "claude".into());
    tasks::RunContext {
        machine: None,
        machine_name: None,
        project: text("project").map(std::path::PathBuf::from).or_else(|| thread.and_then(|t| t.project.clone())),
        workspace: text("workspace").or_else(|| thread.and_then(|t| t.workspace.clone())),
        agent: text("agent").unwrap_or(default_agent),
        access: text("access").unwrap_or_else(|| thread.map(|t| t.access.clone()).unwrap_or_else(|| "full".into())),
        model: text("model").or_else(|| thread.and_then(|t| t.model.clone())),
        effort: text("effort").or_else(|| thread.and_then(|t| t.effort.clone())),
        worktree: false,
        reuse_worktree: None,
        start_branch: None,
    }
}

pub fn resolve_task_binding(
    s: &Shared,
    thread_id: Option<u64>,
    explicit_target: Option<Target>,
    params: &serde_json::Value,
) -> Result<(Target, tasks::Owner, tasks::RunContext), String> {
    let caller_thread = match thread_id {
        Some(id) => Some(s.thread(id).ok_or_else(|| format!("thread {id} not found"))?),
        None => None,
    };
    if let Some(target) = explicit_target {
        let context = match &target {
            Target::Thread(id) => {
                let t = s.thread(*id).ok_or_else(|| format!("thread {id} not found"))?;
                if t.machine.is_some() {
                    return Err("cannot bind a local task to a remote thread".into());
                }
                tasks::RunContext::of_thread(t)
            }
            Target::Bot(bot_id) => {
                let bot = s.store.bot(bot_id).filter(|b| b.device.is_none()).ok_or_else(|| format!("bot {bot_id} not found"))?;
                tasks::RunContext {
                    project: bot.folder.clone(),
                    workspace: bot.workspace.clone(),
                    agent: bot.agent.clone(),
                    access: bot.access.clone(),
                    model: bot.model.clone(),
                    effort: bot.effort.clone(),
                    ..Default::default()
                }
            }
            Target::Group(group_id) => {
                if !s.store.groups.iter().any(|g| g.id == *group_id && g.device.is_none()) {
                    return Err(format!("group {group_id} not found"));
                }
                tasks::RunContext::default()
            }
            Target::NewThread => new_thread_task_context(s, caller_thread, params),
        };
        let owner = match (&target, caller_thread.and_then(|t| t.bot.as_ref())) {
            (Target::Bot(bot_id), Some(caller_bot)) if bot_id == caller_bot => tasks::Owner::Bot(bot_id.clone()),
            _ => tasks::Owner::User,
        };
        return Ok((target, owner, context));
    }
    if let Some(thread) = caller_thread {
        let parent = thread.member_of.and_then(|parent_id| s.thread(parent_id));
        if let Some(parent) = parent {
            if parent.is_bot_chat()
                && let Some(bot_id) = &parent.bot
            {
                let mut ctx = tasks::RunContext::of_thread(thread);
                ctx.machine = None;
                ctx.machine_name = None;
                return Ok((Target::Bot(bot_id.clone()), tasks::Owner::Bot(bot_id.clone()), ctx));
            }
            if parent.is_group_chat()
                && let Some(group_id) = parent.group.as_ref().and_then(|c| c.group.as_ref())
            {
                let mut ctx = tasks::RunContext::of_thread(thread);
                ctx.machine = None;
                ctx.machine_name = None;
                let owner = thread.bot.as_ref().map(|b| tasks::Owner::Bot(b.clone())).unwrap_or(tasks::Owner::User);
                return Ok((Target::Group(group_id.clone()), owner, ctx));
            }
        }
        if thread.is_bot_chat()
            && let Some(bot_id) = &thread.bot
        {
            let mut ctx = tasks::RunContext::of_thread(thread);
            ctx.machine = None;
            ctx.machine_name = None;
            return Ok((Target::Bot(bot_id.clone()), tasks::Owner::Bot(bot_id.clone()), ctx));
        }
        if thread.is_group_chat()
            && let Some(group_id) = thread.group.as_ref().and_then(|c| c.group.as_ref())
        {
            let mut ctx = tasks::RunContext::of_thread(thread);
            ctx.machine = None;
            ctx.machine_name = None;
            return Ok((Target::Group(group_id.clone()), tasks::Owner::User, ctx));
        }
        return Ok((Target::Thread(thread.id), tasks::Owner::User, tasks::RunContext::of_thread(thread)));
    }
    Ok((Target::NewThread, tasks::Owner::User, new_thread_task_context(s, None, params)))
}


