//! Bot migration and transcript helpers shared by runtime and startup.

use super::*;

pub fn tidy_bot_folders(store: &mut Store) -> bool {
    let mut changed = false;
    let private: HashSet<u64> = store.threads.iter().filter(|t| t.is_bot_chat() && t.group.is_some()).map(|t| t.id).collect();
    let folders: HashMap<String, Option<std::path::PathBuf>> = store.bots.iter().map(|b| (b.id.clone(), b.folder.clone())).collect();
    for thread in &mut store.threads {
        if thread.member_of.is_some() && thread.machine.is_none() && thread.project.take().is_some() {
            changed = true;
        }
        // A private chat's folder is its bot's.
        if private.contains(&thread.id)
            && let (Some(bot), Some(group)) = (&thread.bot, &mut thread.group)
            && let Some(folder) = folders.get(bot)
            && group.folder != *folder
        {
            group.folder = folder.clone();
            changed = true;
        }
    }
    for thread in &store.threads {
        match (&thread.bot, thread.member_of) {
            (Some(bot), chat) if chat.is_none_or(|c| private.contains(&c)) => {
                let workspace = crate::paths::bot_dir(bot).join("workspace");
                merge_folder(&crate::paths::thread_dir(thread.id), &workspace, thread.id);
                merge_folder(&crate::paths::bot_dir(bot).join("threads").join(thread.id.to_string()), &workspace, thread.id);
            }
            (None, None) if thread.is_group_chat() => {
                if let Some(group) = thread.group.as_ref().and_then(|c| c.group.as_deref()) {
                    let dir = crate::paths::group_dir(group);
                    merge_folder(&crate::paths::thread_dir(thread.id), &dir.join("workspace"), thread.id);
                    move_into_profile(&dir.join("MEMORY.md"), &bots::group_memory_path(group));
                }
            }
            _ => {}
        }
    }
    for bot in &store.bots {
        // Gone once empty.
        let _ = std::fs::remove_dir(crate::paths::bot_dir(&bot.id).join("threads"));
        // Its memory, from beside its profile into it.
        move_into_profile(&crate::paths::bot_dir(&bot.id).join("MEMORY.md"), &bots::memory_path(&bot.id));
        bots::write_profile(bot);
    }
    for group in &store.groups {
        bots::write_group_profile(group, &store.bots);
    }
    changed
}

/// Send the tasks that continue a bot's chat or a group's, as threads, to
/// the bot or the group: those chats run no agent of their own. Whether
/// there were any.
pub fn retarget_chat_tasks(store: &mut Store) -> bool {
    let mut changed = false;
    for task in &mut store.tasks {
        let Target::Thread(id) = task.target else { continue };
        let Some(thread) = store.threads.iter().find(|t| t.id == id) else { continue };
        let target = match (&thread.bot, thread.group.as_ref().and_then(|c| c.group.clone())) {
            (Some(bot), _) if thread.is_bot_chat() => Target::Bot(bot.clone()),
            (None, Some(group)) if thread.is_group_chat() => Target::Group(group),
            _ => continue,
        };
        task.target = target;
        changed = true;
    }
    changed
}

/// Give each worktree of this device's made before worktrees had ids one,
/// the threads in the same folder the same; it stays where it is. Whether
/// there were any.
pub fn name_worktrees(store: &mut Store) -> bool {
    let mut named: HashMap<std::path::PathBuf, String> = HashMap::new();
    let mut changed = false;
    for thread in store.threads.iter_mut().filter(|t| t.machine.is_none()) {
        let Some(worktree) = thread.worktree.as_mut().filter(|w| w.id.is_empty()) else { continue };
        worktree.id = named.entry(worktree.path.clone()).or_insert_with(|| crate::ids::new(crate::ids::WORKTREE)).clone();
        changed = true;
    }
    changed
}

/// Move file `old` to `new` in a profile, unless `new` is there already.
pub fn move_into_profile(old: &std::path::Path, new: &std::path::Path) {
    if !old.is_file() || new.exists() {
        return;
    }
    if let Some(dir) = new.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(err) = std::fs::rename(old, new) {
        eprintln!("codey: cannot move {} to {}: {err}", old.display(), new.display());
    }
}

/// Make a group of each group chat from before groups were kept apart
/// from their chats, the chat naming it; its folder, kept under the chat's
/// id, goes under the group's. Whether there were any.
pub fn migrate_groups(store: &mut Store) -> bool {
    let mut made = Vec::new();
    for thread in store.threads.iter_mut().filter(|t| t.is_group_chat()) {
        let Some(chat) = thread.group.as_mut().filter(|c| c.group.is_none()) else { continue };
        let mut group = bots::Group::new(thread.title.clone(), chat.bots.clone(), chat.folder.clone());
        group.created_at = if thread.creation_key.is_none() { thread.id / 1000 } else {
            chat.messages.first().map_or(thread.updated_at, |m| m.at)
        };
        chat.group = Some(group.id.clone());
        let (old, new) = (crate::paths::home().join("groups").join(thread.id.to_string()), crate::paths::group_dir(&group.id));
        if old.is_dir() && !new.exists()
            && let Err(err) = std::fs::rename(&old, &new) {
                eprintln!("codey: cannot move {} to {}: {err}", old.display(), new.display());
            }
        made.push(group);
    }
    let changed = !made.is_empty();
    store.groups.extend(made);
    changed
}

/// Move what is in folder `from` into `to`; a name `to` has already goes
/// into a folder for `id` there.
pub fn merge_folder(from: &std::path::Path, to: &std::path::Path, id: u64) {
    let Ok(entries) = std::fs::read_dir(from) else { return };
    let _ = std::fs::create_dir_all(to);
    for entry in entries.flatten() {
        let mut target = to.join(entry.file_name());
        if target.exists() {
            let apart = to.join(format!("from-{id}"));
            let _ = std::fs::create_dir_all(&apart);
            target = apart.join(entry.file_name());
        }
        if let Err(err) = std::fs::rename(entry.path(), &target) {
            eprintln!("codey: cannot move {} to {}: {err}", entry.path().display(), target.display());
        }
    }
    let _ = std::fs::remove_dir(from);
}

/// Whether bot thread `m` is at work, or has work waiting.
pub fn at_work(s: &Shared, m: u64) -> bool {
    s.is_busy(m) || s.has_running_task(m) || s.pending_prompts.contains_key(&m)
}

/// Whether bot thread `m` is due a fresh session: its context has grown
/// large, or gone cold (its prompt cache expired), so the next message
/// would pay for all of it again.
pub fn worn(s: &Shared, m: u64) -> bool {
    s.thread(m).is_some_and(|t| {
        let large = t.context.is_some_and(|c| c.tokens >= crate::threads::LARGE_CONTEXT_TOKENS);
        let cold = t.last_turn_at().is_some_and(|at| crate::threads::now_secs().saturating_sub(at) >= crate::threads::CACHE_TTL_SECS);
        large || cold
    })
}

/// Write the transcript of topic `ix` of private chat `group` with `bot`.
pub fn save_topic_transcript(store: &Store, bot: &str, group: &bots::Chat, ix: usize) {
    let Some(topic) = group.topics.get(ix) else { return };
    let end = group.topics.get(ix + 1).map_or(group.messages.len(), |next| next.from).min(group.messages.len());
    let messages = &group.messages[topic.from.min(end)..end];
    let lines: Vec<(String, String)> = messages
        .iter()
        .filter(|m| !m.error && !m.work_only())
        .map(|m| ((if m.from.is_some() { "You" } else { "User" }).to_string(), m.text.clone()))
        .collect();
    let title = messages.iter().find(|m| m.from.is_none()).map_or_else(String::new, |m| topic_title(&m.text));
    let Some(member) = store.threads.iter().find(|t| t.id == topic.thread) else { return };
    let started = if member.creation_key.is_some() {
        messages.first().map_or(member.updated_at, |m| m.at)
    } else {
        topic.thread / 1000
    };
    bots::save_transcript(bot, &bots::transcript_name("", topic.thread, started), &bots::transcript(&title, started, &lines));
}

/// A topic named by the message that opened it.
pub fn topic_title(text: &str) -> String {
    text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().chars().take(60).collect()
}

/// The topic of private chat `chat` that its messages from `from` on go
/// to, and the prompt that gives them. Stays on the current topic unless a
/// fresh topic was explicitly requested (e.g. a scheduled task with `fresh`).
pub fn next_topic(s: &mut Shared, chat: u64, me: &Bot, from: usize) -> (u64, String) {
    let Some(thread) = s.thread(chat) else { return (chat, String::new()) };
    let group = thread.group.clone().unwrap_or_default();
    let workspace = thread.workspace.clone();
    let current = group.topics.last().map(|t| t.thread).filter(|m| s.thread(*m).is_some());
    let keep = current.filter(|m| at_work(s, *m) || !group.new_topic);
    let (member, fresh) = match keep {
        Some(member) => (member, false),
        None => {
            let title = group
                .messages
                .get(from..)
                .and_then(|slice| slice.iter().find(|m| m.from.is_none()))
                .or_else(|| group.messages.get(from))
                .map(|m| topic_title(&m.text))
                .unwrap_or_default();
            let mut topic = bot_thread(me, format!("{} · {title}", me.name));
            topic.agent.clone_from(&thread.agent);
            topic.model.clone_from(&thread.model);
            topic.effort.clone_from(&thread.effort);
            topic.access.clone_from(&thread.access);
            // It works in its chat's workspace.
            topic.project = None;
            topic.member_of = Some(chat);
            topic.workspace = workspace;
            let member = topic.id;
            s.store.threads.push(topic);
            (member, true)
        }
    };
    let from = from.min(group.messages.len());
    let text = bots::chat_prompt(me, &group.messages[..from], &group.messages[from..], fresh);
    if let Some(group) = s.thread_mut(chat).and_then(|t| t.group.as_mut()) {
        if fresh {
            group.topics.push(bots::Topic { thread: member, from });
            group.new_topic = false;
        }
        group.members.insert(me.id.clone(), member);
        group.seen.insert(me.id.clone(), group.messages.len());
    }
    (member, text)
}

/// A bot's private chat, as the user sees it: a group of one, whose
/// topics work in the bot's folder, else its workspace.
pub fn bot_chat_thread(bot: &Bot) -> Thread {
    let mut thread = bot_thread(bot, bot.name.clone());
    thread.project = None;
    thread.group = Some(bots::Chat { bots: vec![bot.id.clone()], folder: bot.folder.clone(), ..Default::default() });
    thread
}

/// Seed a private bot chat with its opening greeting when nothing has been said yet.
pub fn ensure_bot_greeting(thread: &mut Thread, bot: &Bot) -> bool {
    let Some(group) = &mut thread.group else { return false };
    if !group.messages.is_empty() {
        return false;
    }
    group.messages.push(GroupMessage::bot(&bot.id, bots::greeting(bot), false));
    true
}

/// Seed any existing empty local private bot chats with their opening greeting.
pub fn ensure_bot_greetings(store: &mut Store) -> bool {
    let bots: HashMap<String, Bot> = store
        .bots
        .iter()
        .filter(|b| b.device.is_none())
        .map(|b| (b.id.clone(), b.clone()))
        .collect();
    let mut changed = false;
    for thread in &mut store.threads {
        if thread.machine.is_none()
            && thread.is_bot_chat()
            && let Some(bot) = thread.bot.as_deref().and_then(|id| bots.get(id))
        {
            changed |= ensure_bot_greeting(thread, bot);
        }
    }
    changed
}

pub fn set_bot_model(thread: &mut Thread, agent: &str, model: &Option<String>) {
    if thread.agent == agent && thread.model == *model {
        return;
    }
    let label = |id: &str, model: Option<&str>| {
        let name = crate::threads::agent_name(id);
        model.map_or_else(|| name.clone(), |m| format!("{name} · {m}"))
    };
    let from = label(&thread.agent, thread.model.as_deref());
    thread.switch(agent.to_owned(), model.clone(), from, label(agent, model.as_deref()));
}

/// A model choice (including its effort) and an access choice follow the
/// bot's edited defaults independently until customized in this chat.
pub fn update_private_chat_defaults(thread: &mut Thread, previous: Option<&Bot>, bot: &Bot) {
    if previous.is_none_or(|old| old.agent == thread.agent && old.model == thread.model && old.effort == thread.effort) {
        set_bot_model(thread, &bot.agent, &bot.model);
        thread.effort.clone_from(&bot.effort);
    }
    if previous.is_none_or(|old| old.access == thread.access) {
        thread.access.clone_from(&bot.access);
    }
}

/// Turn bots' private chats from before topics, each a thread of its own,
/// into topics of one chat per bot, oldest first. Whether any were.
pub fn migrate_bot_chats(store: &mut Store) -> bool {
    let mut changed = false;
    for bot in store.bots.clone() {
        let mut legacy: Vec<u64> = store
            .threads
            .iter()
            .filter(|t| t.bot.as_deref() == Some(&bot.id) && t.member_of.is_none() && t.group.is_none())
            .map(|t| t.id)
            .collect();
        if legacy.is_empty() {
            continue;
        }
        changed = true;
        legacy.sort();
        let existing = store.threads.iter().find(|t| t.is_bot_chat() && t.group.is_some() && t.bot.as_deref() == Some(&bot.id));
        let chat = match existing {
            Some(chat) => chat.id,
            None => {
                let mut chat = bot_chat_thread(&bot);
                let newest = legacy.last().and_then(|id| store.threads.iter().find(|t| t.id == *id));
                chat.workspace = newest.and_then(|t| t.workspace.clone()).or_else(|| store.bot_workspace(&bot).map(|w| w.id.clone()));
                chat.updated_at = 0;
                let id = chat.id;
                store.threads.insert(0, chat);
                id
            }
        };
        for id in legacy {
            let Some(ix) = store.threads.iter().position(|t| t.id == id) else { continue };
            if store.threads[ix].items.is_empty() {
                let thread = store.threads.remove(ix);
                delete_thread_files(&thread);
                let _ = std::fs::remove_dir_all(crate::paths::bot_dir(&bot.id).join("threads").join(id.to_string()));
                continue;
            }
            let thread = &mut store.threads[ix];
            let messages = chat_messages(&thread.items, &bot.id, id, thread.updated_at);
            thread.member_of = Some(chat);
            thread.title = format!("{} · {}", bot.name, thread.title);
            let updated = thread.updated_at;
            let Some(chat) = store.threads.iter_mut().find(|t| t.id == chat) else { continue };
            chat.updated_at = chat.updated_at.max(updated);
            let Some(group) = chat.group.as_mut() else { continue };
            group.topics.push(bots::Topic { thread: id, from: group.messages.len() });
            group.messages.extend(messages);
            group.members.insert(bot.id.clone(), id);
            group.seen.insert(bot.id.clone(), group.messages.len());
        }
        if let Some(group) = store.threads.iter().find(|t| t.id == chat).and_then(|t| t.group.as_ref()) {
            for ix in 0..group.topics.len() {
                save_topic_transcript(store, &bot.id, group, ix);
            }
        }
    }
    changed
}

/// The messages of a thread with `bot` written in `thread`: each of the
/// user's, and what the bot answered it.
pub fn chat_messages(items: &[ChatItem], bot: &str, thread: u64, updated: u64) -> Vec<GroupMessage> {
    let starts: Vec<usize> = items.iter().enumerate().filter(|(_, i)| matches!(i, ChatItem::User(_))).map(|(ix, _)| ix).collect();
    let mut messages = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let turn = &items[start..starts.get(n + 1).copied().unwrap_or(items.len())];
        let ChatItem::User(said) = &turn[0] else { continue };
        let at = turn
            .iter()
            .find_map(|i| match i {
                ChatItem::TurnEnd { at, .. } => *at,
                _ => None,
            })
            .unwrap_or(updated);
        let mut user = GroupMessage::user(said.text.clone(), said.images.clone());
        user.at = at;
        messages.push(user);
        if let Some(mut reply) = member_reply(items, thread, start..start + turn.len(), bot, true) {
            reply.at = at;
            messages.push(reply);
        }
    }
    messages
}

/// Build the reply from this turn only. A private tool-only turn stays available
/// in the chat, including images saved on its tools.
pub fn member_reply(transcript: &[ChatItem], member: u64, work: Range<usize>, bot: &str, private: bool) -> Option<GroupMessage> {
    let items = transcript.get(work.clone())?;
    let (reply, error) = turn_answer(items);
    let mut message = match (reply, error) {
        (Some(text), _) if !bots::is_pass(&text) => GroupMessage::bot(bot, text, false),
        (None, Some(error)) => GroupMessage::bot(bot, error, true),
        (None, None) if private && items.iter().any(|i| matches!(i, ChatItem::Tool { .. } | ChatItem::Plan(_) | ChatItem::Approval { .. })) => {
            GroupMessage::bot(bot, String::new(), false)
        }
        _ => return None,
    };
    message.thread = Some(member);
    message.work = Some(work);
    Some(message)
}

/// Older replies have no item range. Match a recorded reply only when both
/// the parent message and its completed member turn are unambiguous.
pub fn link_historical_bot_work(store: &mut Store) -> bool {
    let mut members: HashMap<u64, Vec<&Thread>> = HashMap::new();
    for thread in &store.threads {
        if let Some(parent) = thread.member_of {
            members.entry(parent).or_default().push(thread);
        }
    }
    let mut found = Vec::new();
    for (chat_ix, chat) in store.threads.iter().enumerate() {
        let Some(group) = &chat.group else { continue };
        let mut wanted = HashMap::new();
        for (ix, reply) in group.messages.iter().enumerate() {
            let Some(bot) = reply.from.as_deref() else { continue };
            // A pre-launch error had no member transcript.
            if reply.work.is_some() || reply.error && reply.thread.is_none() { continue; }
            let key = (bot, reply.thread, reply.at, reply.error, reply.text.as_str());
            wanted.entry(key).and_modify(|row| *row = None).or_insert(Some(ix));
        }
        if wanted.is_empty() { continue; }
        let mut matches = HashMap::new();
        for member in members.get(&chat.id).into_iter().flatten() {
            let Some(bot) = member.bot.as_deref() else { continue };
            let mut offset = 0;
            for segment in member.items.split_inclusive(|i| matches!(i, ChatItem::TurnEnd { .. })) {
                let end = offset + segment.len();
                let base = offset;
                offset = end;
                let Some(ChatItem::TurnEnd { at: Some(at), .. }) = segment.last() else { continue };
                let mut users = segment.iter().enumerate().filter(|(_, i)| matches!(i, ChatItem::User(_)));
                let Some((first, _)) = users.next() else { continue };
                if users.next().is_some() { continue; }
                let (text, error) = match turn_answer(&segment[first..]) {
                    (Some(text), _) => (text, false),
                    (None, Some(error)) => (error, true),
                    _ => continue,
                };
                for thread in [Some(member.id), None] {
                    if let Some(Some(ix)) = wanted.get(&(bot, thread, *at, error, text.as_str())) {
                        matches.entry(*ix).and_modify(|matched| *matched = None)
                            .or_insert(Some((member.id, base + first..end)));
                    }
                }
            }
        }
        found.extend(matches.into_iter().filter_map(|(row, matched)| {
            matched.map(|(member, work)| (chat_ix, row, member, work))
        }));
    }
    let changed = !found.is_empty();
    for (chat, row, member, work) in found {
        if let Some(group) = &mut store.threads[chat].group {
            group.messages[row].thread = Some(member);
            group.messages[row].work = Some(work);
        }
    }
    changed
}

/// A new thread for `bot` to work in.
pub fn bot_thread(bot: &Bot, title: String) -> Thread {
    let mut thread = Thread::new(bot.folder.clone(), bot.agent.clone(), bot.access.clone());
    thread.title = title;
    thread.model = bot.model.clone();
    thread.effort = bot.effort.clone();
    thread.bot = Some(bot.id.clone());
    thread
}

/// What the last turn of `items` answered: the text after its last step of
/// work (or its last text, when it ended on a step), and its error, if any.
pub fn turn_answer(items: &[ChatItem]) -> (Option<String>, Option<String>) {
    let start = items.iter().rposition(|i| matches!(i, ChatItem::User(_))).map_or(0, |ix| ix + 1);
    let turn = &items[start..];
    let error = turn.iter().rev().find_map(|i| match i {
        ChatItem::Error(e) => Some(e.clone()),
        _ => None,
    });
    let last_work = turn.iter().rposition(|i| matches!(i, ChatItem::Tool { .. } | ChatItem::Approval { .. }));
    let after: Vec<&str> = turn
        .iter()
        .skip(last_work.map_or(0, |ix| ix + 1))
        .filter_map(|i| match i {
            ChatItem::Assistant(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let text = if after.is_empty() {
        turn.iter().rev().find_map(|i| match i {
            ChatItem::Assistant(text) => Some(text.clone()),
            _ => None,
        })
    } else {
        Some(after.join("\n\n"))
    };
    (text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()), error)
}

