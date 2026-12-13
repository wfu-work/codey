//! Desktop action dispatch, remote bot action forwarding, and preference/edit application.

use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotProfile {
    pub name: String,
    pub avatar: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub enum Action {
    Save(Box<Edits>),
    Announce(HubEvent),
    Detect(Option<String>),
    RefreshHosts,
    Enqueue(u64, UserMessage),
    Dispatch(u64, bool),
    RemovePending(u64, String),
    RetryPending(u64, String),
    Stop(u64),
    Answer(u64, String, String),
    AnswerQuestion(u64, String, Option<std::collections::HashMap<String, Vec<String>>>),
    DeleteWorkspace(String),
    RemoveThread(u64, bool),
    SaveTask(Box<ScheduledTask>),
    DeleteTask(String),
    EnableTask(String, bool),
    RunTask(String),
    Read(u64),
    LoadThread(u64),
    CreateBot {
        profile: BotProfile,
        preferred_agent: Option<String>,
        access: String,
        workspace: Option<String>,
    },
    EditBotProfile {
        id: String,
        profile: BotProfile,
    },
    SaveBot {
        bot: Bot,
        memory: Option<(String, String)>,
    },
    DeleteBot(String),
    BotChat(String),
    SaveGroup {
        group: Group,
        workspace: Option<String>,
    },
    SendToGroup(u64, UserMessage),
    StopGroup(u64),
}

/// These ids name profile directories, including ids imported from older
/// installations. Only a single portable file name may reach the filesystem.
pub fn check_profile_id(id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty()
            && id != "."
            && id != ".."
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c)),
        "invalid bot or group ID"
    );
    Ok(())
}

fn edit_memory(id: &str, before: &str, after: &str) -> Result<()> {
    let path = bots::memory_path(id);
    let current = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err.into()),
    };
    if current == after {
        return Ok(());
    }
    anyhow::ensure!(
        current == before,
        "This bot's memory changed. Reopen its settings to edit the latest memory."
    );
    std::fs::create_dir_all(crate::paths::bot_profile_dir(id))?;
    agl::config::write_private(&path, after.as_bytes())
}

fn check_chat(s: &Shared, id: u64) -> Result<()> {
    anyhow::ensure!(
        s.thread(id)
            .is_some_and(|t| t.machine.is_none() && t.group.is_some()),
        "this chat is no longer available on this device"
    );
    Ok(())
}

/// If `action` targets a bot, group, or bot/group chat on another device,
/// return that device's machine id so the action runs there via RPC.
/// Returns `Err` when an action explicitly targets an SSH server that does not
/// host its own Codey service, rather than silently mutating local state.
pub(super) fn remote_bot_machine(engine: &rt::Model<Engine>, action: &Action) -> Result<Option<String>> {
    let check_remote = |machine: Option<String>| -> Result<Option<String>> {
        let Some(m) = machine else { return Ok(None) };
        if crate::ssh::is_ssh(&m) && !crate::ssh::keeps_own(&m) {
            let name = crate::remote::name_of(&m);
            bail!("{name} does not run a Codey service that hosts bots yet.");
        }
        Ok(Some(m))
    };
    engine.update(|e, _| {
        let shared = e.shared();
        let s = shared.borrow();
        let target = match action {
            Action::CreateBot { workspace, .. } => workspace
                .as_ref()
                .and_then(|id| s.store.workspaces.iter().find(|w| &w.id == id))
                .and_then(|w| w.device.clone()),
            Action::EditBotProfile { id, .. } | Action::DeleteBot(id) | Action::BotChat(id) => {
                s.store.bot(id).and_then(|b| b.device.clone())
            }
            Action::SaveGroup { group, workspace } => group.device.clone().or_else(|| {
                workspace
                    .as_ref()
                    .and_then(|id| s.store.workspaces.iter().find(|w| &w.id == id))
                    .and_then(|w| w.device.clone())
            }),
            Action::SendToGroup(id, _) | Action::StopGroup(id) => {
                if s.thread(*id).is_some_and(|t| t.group.is_some()) {
                    s.remote_owner(*id)
                } else {
                    None
                }
            }
            _ => None,
        };
        check_remote(target)
    })
}

pub(super) async fn act_remote_bot(engine: rt::Model<Engine>, machine: String, action: Action) -> Result<Value> {
    let result = match action {
        Action::CreateBot { profile, preferred_agent, access, workspace } => {
            let reply = crate::live::ask(
                machine.clone(),
                "bots.create",
                json!({
                    "profile": profile,
                    "preferred_agent": preferred_agent,
                    "access": access,
                    "workspace": workspace,
                }),
            )
            .await
            .map_err(|err| anyhow!(err))?;
            let bot: Bot = serde_json::from_value(reply["bot"].clone())
                .context("remote device returned no bot")?;
            let id = bot.id.clone();
            engine.update(|e, cx| e.apply_remote_bot(machine, bot, cx));
            json!(id)
        }
        Action::EditBotProfile { id, profile } => {
            check_profile_id(&id)?;
            let reply = crate::live::ask(
                machine.clone(),
                "bots.edit_profile",
                json!({ "id": id, "profile": profile }),
            )
            .await
            .map_err(|err| anyhow!(err))?;
            let bot: Bot = serde_json::from_value(reply["bot"].clone())
                .context("remote device returned no bot")?;
            engine.update(|e, cx| e.apply_remote_bot(machine, bot, cx));
            Value::Null
        }
        Action::DeleteBot(id) => {
            check_profile_id(&id)?;
            crate::live::ask(machine.clone(), "bots.delete", json!({ "id": id }))
                .await
                .map_err(|err| anyhow!(err))?;
            engine.update(|e, cx| e.apply_remote_bot_deleted(&machine, &id, cx));
            Value::Null
        }
        Action::BotChat(id) => {
            check_profile_id(&id)?;
            let existing = engine.update(|e, _| {
                e.shared()
                    .borrow()
                    .store
                    .threads
                    .iter()
                    .filter(|t| {
                        t.machine.as_deref() == Some(machine.as_str())
                            && t.is_bot_chat()
                            && t.group.as_ref().is_some_and(|g| !g.messages.is_empty())
                            && t.bot.as_deref() == Some(id.as_str())
                    })
                    .max_by_key(|t| (!t.settled, t.updated_at, t.id))
                    .map(|t| t.id)
            });
            if let Some(chat_id) = existing {
                json!(chat_id)
            } else {
                let reply = crate::live::ask(machine.clone(), "bots.chat", json!({ "id": id }))
                    .await
                    .map_err(|err| anyhow!(err))?;
                let chat_id = reply["id"].as_u64().context("remote device returned no chat ID")?;
                if let Ok(thread) = serde_json::from_value::<Thread>(reply["thread"].clone()) {
                    engine.update(|e, cx| e.apply_remote_bot_thread(machine, thread, cx));
                }
                json!(chat_id)
            }
        }
        Action::SaveGroup { mut group, workspace } => {
            check_profile_id(&group.id)?;
            group.device = None;
            let reply = crate::live::ask(
                machine.clone(),
                "groups.save",
                json!({ "group": group, "workspace": workspace }),
            )
            .await
            .map_err(|err| anyhow!(err))?;
            let chat_id = reply["id"].as_u64().context("remote device returned no chat ID")?;
            let saved_group: Group = serde_json::from_value(reply["group"].clone()).unwrap_or(group);
            let thread = serde_json::from_value::<Thread>(reply["thread"].clone()).ok();
            engine.update(|e, cx| e.apply_remote_group(machine, saved_group, thread, cx));
            json!(chat_id)
        }
        Action::SendToGroup(id, mut message) => {
            // Ensure any just-picked model/agent/access patch lands on the owner before dispatching.
            crate::live::flush_patches(&machine).await;
            if !message.images.is_empty() {
                message.images = crate::hub::resolve_attachments_for_target(
                    Some(&machine),
                    &message.images,
                    &message.attachment_machines,
                )
                .await
                .map_err(|err| anyhow!(err))?;
                message.attachment_machines.clear();
            }
            let reply = crate::live::ask(
                machine.clone(),
                "bots.send",
                json!({ "id": id, "message": message }),
            )
            .await
            .map_err(|err| anyhow!(err))?;
            if let Ok(thread) = serde_json::from_value::<Thread>(reply["thread"].clone()) {
                engine.update(|e, cx| e.apply_remote_bot_thread(machine, thread, cx));
            }
            reply.get("turns").cloned().unwrap_or_else(|| json!([]))
        }
        Action::StopGroup(id) => {
            crate::live::ask(machine, "bots.stop", json!({ "id": id }))
                .await
                .map_err(|err| anyhow!(err))?;
            Value::Null
        }
        _ => bail!("unsupported remote bot action"),
    };
    Ok(json!({"revision": CORE_STATE.current_revision(), "instance": CORE_STATE.instance(), "result": result}))
}

pub(super) fn act(e: &mut Engine, cx: &mut Cx<Engine>, action: Action) -> Result<Value> {
    let mut result = Value::Null;
    match action {
        Action::Save(edits) => apply_edits(e, cx, *edits)?,
        Action::Announce(event) => e.announce(event, cx),
        Action::Detect(machine) => e.detect_agents(machine, cx),
        Action::RefreshHosts => e.refresh_hosts(cx),
        Action::Enqueue(id, message) => {
            anyhow::ensure!(e.shared().borrow().thread(id).is_some(), "thread is gone");
            e.enqueue(id, message, cx);
            cx.emit(HubEvent::ThreadChanged(id));
        }
        Action::Dispatch(id, steer) => e.dispatch_prompt(id, steer, cx),
        Action::RemovePending(id, turn) => e.remove_pending_prompt(id, &turn, cx),
        Action::RetryPending(id, turn) => e.retry_pending_prompt(id, &turn, cx),
        Action::Stop(id) => e.stop(id, cx),
        Action::Answer(id, req, decision) => e.answer(id, req, &decision, cx),
        Action::AnswerQuestion(id, req, answers) => e.answer_question(id, req, answers, cx),
        Action::DeleteWorkspace(id) => e.delete_workspace(&id, cx),
        Action::RemoveThread(id, propagate) => e.remove_thread(id, propagate, cx),
        Action::SaveTask(task) => e.save_task(*task, cx),
        Action::DeleteTask(id) => e.delete_task(&id, cx),
        Action::EnableTask(id, enabled) => e.set_task_enabled(&id, enabled, cx),
        Action::RunTask(id) => e.run_task_now(&id, cx),
        Action::CreateBot { profile, preferred_agent, access, workspace } => {
            let (agent, model, effort) = match profile.agent.filter(|a| !a.is_empty()) {
                Some(agent) => (agent, profile.model.filter(|m| m != "default"), profile.effort),
                None => {
                    let shared = e.shared();
                    let s = shared.borrow();
                    let detected = s.agents_cache().get(&None)
                        .and_then(|result| result.as_deref().ok())
                        .unwrap_or_default();
                    let agent = bots::available_agent(detected, &s.store.enabled_agents, preferred_agent.as_deref())
                        .map(|agent| agent.id.clone())
                        .unwrap_or_default();
                    (agent, None, None)
                }
            };
            let bot = Bot {
                description: profile.description,
                instructions: profile.instructions.unwrap_or_default(),
                model,
                effort,
                workspace,
                ..Bot::new(profile.name, profile.avatar, agent, access)
            };
            anyhow::ensure!(e.shared().borrow().store.bot(&bot.id).is_none(), "bot ID is already in use");
            result = json!(bot.id);
            e.save_bot(bot, cx);
        }
        Action::EditBotProfile { id, profile } => {
            check_profile_id(&id)?;
            let mut bot = e.shared().borrow().store.bot(&id).filter(|b| b.device.is_none()).cloned().context("bot is gone")?;
            bot.name = profile.name;
            bot.avatar = profile.avatar;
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
            let saved = bot.clone();
            e.save_bot(bot, cx);
            if set_model {
                e.sync_bot_chat_model(&saved, cx);
            }
            if set_access {
                e.sync_bot_chat_access(&saved, cx);
            }
        }
        Action::SaveBot { bot, memory } => {
            check_profile_id(&bot.id)?;
            anyhow::ensure!(bot.device.is_none(), "bot belongs to another device");
            if let Some((before, after)) = memory {
                edit_memory(&bot.id, &before, &after)?;
            }
            e.save_bot(bot, cx);
        }
        Action::DeleteBot(id) => {
            check_profile_id(&id)?;
            anyhow::ensure!(e.shared().borrow().store.bot(&id).is_some_and(|b| b.device.is_none()), "bot is gone");
            e.delete_bot(&id, cx);
        }
        Action::BotChat(id) => {
            check_profile_id(&id)?;
            result = json!(e.bot_chat(&id, cx).context("bot is gone")?);
        }
        Action::SaveGroup { group, workspace } => {
            check_profile_id(&group.id)?;
            {
                let shared = e.shared();
                let s = shared.borrow();
                anyhow::ensure!(
                    group.bots.iter().all(|id| s.store.bot(id).is_some_and(|b| b.device.is_none())),
                    "a bot in this group was removed"
                );
            }
            result = json!(e.save_group(group, workspace, cx));
        }
        Action::SendToGroup(id, message) => {
            check_chat(&e.shared().borrow(), id)?;
            result = json!(e.send_to_group(id, message, cx));
        }
        Action::StopGroup(id) => {
            check_chat(&e.shared().borrow(), id)?;
            e.stop_group(id, cx);
        }
        Action::Read(id) => {
            e.shared().borrow_mut().unread.remove(&id);
        }
        Action::LoadThread(id) => {
            e.load_remote_thread(id, cx);
        }
    }
    cx.notify();
    Ok(json!({"revision": CORE_STATE.current_revision(), "instance": CORE_STATE.instance(), "result": result}))
}

// Only fields the UI edits travel back. A stale view can never replace
// transcripts, native session IDs, pending approvals, or scheduler records.
macro_rules! preference_fields {
    ($f:ident) => {
        $f!(
            agent,
            access,
            model,
            effort,
            favorites,
            projects,
            last_project,
            tab,
            sidebar_tabs,
            sidebar_layout,
            theme,
            typography,
            machine,
            enabled_agents,
            remote_enabled_agents,
            agent_args,
            language,
            auto_archive_days,
            idle_compaction,
            flat_project_threads,
            project_sort,
            tabs,
            remote_dirs,
            active_workspace,
            windows,
            workspace_themes
        )
    };
}
pub(super) fn preferences(s: &Store) -> Value {
    let mut map = serde_json::Map::new();
    macro_rules! get { ($($field:ident),*) => { $(map.insert(stringify!($field).into(), json!(&s.$field));)* }; }
    preference_fields!(get);
    Value::Object(map)
}

pub fn set_preferences(s: &mut Store, values: &Value) -> Result<()> {
    macro_rules! set { ($($field:ident),*) => { $(if let Some(v) = values.get(stringify!($field)) {
        s.$field = serde_json::from_value(v.clone())?;
    })* }; }
    preference_fields!(set);
    s.sidebar_tabs = s.sidebar_tabs.normalized();
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
pub struct Edits {
    pub(super) prefs: serde_json::Map<String, Value>,
    pub(super) workspaces: HashMap<String, Value>,
    pub(super) threads: HashMap<u64, Value>,
    pub(super) new_threads: Vec<Thread>,
}

impl Edits {
    pub(super) fn empty(&self) -> bool {
        self.prefs.is_empty()
            && self.workspaces.is_empty()
            && self.threads.is_empty()
            && self.new_threads.is_empty()
    }
}

fn apply_edits(e: &mut Engine, cx: &mut Cx<Engine>, edits: Edits) -> Result<()> {
    let shared = e.shared();
    let mut s = shared.borrow_mut();
    for t in &edits.new_threads {
        if let Some(existing) = s.thread(t.id) {
            anyhow::ensure!(
                t.creation_key.is_some() && existing.creation_key == t.creation_key,
                "thread ID {} is in use",
                t.id
            );
        } else {
            // Bot chats and topics are created by the engine. A delayed
            // desktop edit cannot recreate a deleted one or supply its history.
            anyhow::ensure!(
                t.group.is_none() && t.bot.is_none() && t.member_of.is_none(),
                "the service owns bot and group chats"
            );
        }
    }
    // Decode the complete edit before changing anything. In particular, an
    // older desktop sending an incompatible field cannot leave half an edit.
    let prefs = Value::Object(edits.prefs);
    set_preferences(&mut Store::default(), &prefs)?;
    let mut workspaces = s.store.workspaces.clone();
    for (id, changes) in edits.workspaces {
        if let Some(ws) = workspaces.iter_mut().find(|w| w.id == id) {
            let mut value = serde_json::to_value(&*ws)?;
            value
                .as_object_mut()
                .unwrap()
                .extend(changes.as_object().context("invalid workspace")?.clone());
            *ws = serde_json::from_value(value)?;
        } else if changes.get("id").is_some() {
            let workspace: Workspace = serde_json::from_value(changes)?;
            anyhow::ensure!(workspace.id == id, "workspace ID mismatch");
            workspaces.push(workspace);
        }
    }
    let mut patches = Vec::new();
    for (id, delta) in edits.threads {
        let Some(thread) = s.thread(id) else { continue };
        let mut value = json!(Patch::of(thread));
        value
            .as_object_mut()
            .unwrap()
            .extend(delta.as_object().context("invalid thread")?.clone());
        let _: Patch = serde_json::from_value(value.clone())?;
        patches.push((id, value));
    }
    set_preferences(&mut s.store, &prefs)?;
    s.store.workspaces = workspaces;
    for t in edits.new_threads {
        if s.thread(t.id).is_some() {
            continue;
        }
        cx.emit(HubEvent::ThreadChanged(t.id));
        s.store.threads.insert(0, t);
    }
    drop(s);
    for (id, value) in patches {
        e.patch(id, &value, cx).map_err(|err| anyhow!(err))?;
    }
    if prefs.get("enabled_agents").is_some() {
        e.configure_pending_bots(cx);
    }
    if prefs.get("auto_archive_days").is_some() {
        e.sweep_auto_archive(cx);
    }
    if prefs.get("idle_compaction").is_some() {
        e.sweep_idle_compaction(cx);
    }
    shared.borrow().store.save();
    if prefs.get("language").is_some() {
        crate::i18n::apply(crate::i18n::preference_from_setting(
            shared.borrow().store.language.clone(),
        ));
    }
    Ok(())
}
