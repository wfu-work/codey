//! Hub behavior tests kept separate from the production orchestration code.

use super::*;
use crate::bots::{Bot, GroupMessage};
use crate::threads::{ChatItem, Store, UserMessage};
use super::{
    bot_chat_thread, bot_thread, chat_messages, ensure_bot_greetings, estimate_items_bytes,
    link_historical_bot_work, member_reply, merge_folder, next_topic, turn_answer,
    update_private_chat_defaults, Engine, PendingPrompt, PromptState, RemoteTranscript, Shared,
};

#[cfg(test)]
mod shared_project_tests {
    use super::*;

    #[test]
    fn active_threads_cannot_share_a_project_without_a_worktree() {
        let project = std::env::temp_dir().join(format!("codey-shared-project-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&project).unwrap();
        let mut shared = Shared::new(Store::default());
        shared.reserve_shared_project(1, &project).unwrap();
        shared.running.insert(1);

        assert!(shared.reserve_shared_project(2, &project).is_err());
        shared.running.remove(&1);
        assert!(shared.reserve_shared_project(2, &project).is_ok());

        let _ = std::fs::remove_dir_all(project);
    }
}

#[cfg(test)]
mod bot_tests {
    // Not `super::*`: gpui's `test` attribute would shadow the standard one.
    use super::{ChatItem, chat_messages, merge_folder, turn_answer};

    #[test]
    fn historical_replies_only_link_to_unambiguous_work_in_their_own_member() {
        use super::{Bot, GroupMessage, Store, bot_chat_thread, bot_thread, link_historical_bot_work};
        let bot = Bot::new("Ada".into(), "A".into(), "codex".into(), "ask".into());
        let mut chat = bot_chat_thread(&bot);
        let mut member = bot_thread(&bot, "topic".into());
        member.member_of = Some(chat.id);
        let mut replies = Vec::new();
        for (at, text, error) in [(1, "same", false), (2, "same", false), (3, "repeat", false), (3, "repeat", false), (4, "failure", true)] {
            member.items.extend([
                ChatItem::User("work".into()),
                if error { ChatItem::Error(text.into()) } else { ChatItem::Assistant(text.into()) },
                ChatItem::TurnEnd { at: Some(at), ms: None, usage: None },
            ]);
            let mut reply = GroupMessage::bot(&bot.id, text.into(), error);
            reply.at = at;
            reply.thread = Some(member.id);
            replies.push(reply);
        }
        let mut before_start = replies.last().unwrap().clone();
        before_start.thread = None;
        replies.push(before_start);
        chat.group.as_mut().unwrap().messages = replies;
        let mut store = Store::default();
        store.threads.extend([chat, member]);
        assert!(link_historical_bot_work(&mut store));
        assert!(!link_historical_bot_work(&mut store));
        let replies = &store.threads[0].group.as_ref().unwrap().messages;
        let ranges: Vec<_> = replies.iter().map(|r| r.work.clone()).collect();
        assert_eq!(ranges, [Some(0..3), Some(3..6), None, None, Some(12..15), None]);
    }

    #[test]
    fn private_tool_only_work_survives_and_is_not_replayed_as_speech() {
        use super::{Bot, Shared, Store, bot_chat_thread, bot_thread, member_reply};
        use crate::{bots, threads::ToolStatus};
        let bot = Bot::new("Ada".into(), "A".into(), "codex".into(), "ask".into());
        let mut chat = bot_chat_thread(&bot);
        let mut member = bot_thread(&bot, "topic".into());
        member.member_of = Some(chat.id);
        let (parent, id) = (chat.id, member.id);
        chat.group.as_mut().unwrap().members.insert(bot.id.clone(), id);
        member.items.extend([
            ChatItem::User("draw".into()),
            ChatItem::Tool { id: "draw".into(), title: "Draw".into(), status: ToolStatus::Done,
                detail: None, path: None, output: None, code: None, images: vec!["result.png".into()] },
            ChatItem::TurnEnd { at: Some(1), ms: None, usage: None },
            ChatItem::User("next".into()),
        ]);
        let result = member_reply(&member.items, id, 0..3, &bot.id, true).unwrap();
        assert!(result.work_only());
        assert!(member_reply(&member.items, id, 0..3, &bot.id, false).is_none());
        let migrated = chat_messages(&member.items[..3], &bot.id, id, 1);
        assert!(migrated[1].work_only());
        assert_eq!(migrated[1].work, Some(0..3));
        let passed = [ChatItem::User("skip".into()), ChatItem::Assistant(bots::PASS.into())];
        assert_eq!(chat_messages(&passed, &bot.id, id, 1).len(), 1);
        let said = bots::GroupMessage::user("continue".into(), vec![]);
        assert_eq!(bots::chat_prompt(&bot, std::slice::from_ref(&result), &[said], true), "continue");

        let mut state = Shared::new(Store::default());
        state.store.threads.extend([chat, member]);
        assert_eq!(state.bot_reply_turn(parent, &result), Some((id, 0..3)));
        assert_eq!(state.bot_reply_turn(parent + 1, &result), None);
        assert_eq!(state.bot_active_turn(parent, &bot.id), None);
        state.member_turns.insert(id, ("next".into(), 3));
        assert_eq!(state.bot_active_turn(parent, &bot.id), Some((id, 3..4)));
    }

    #[test]
    fn private_chat_choices_reach_existing_and_new_topics_without_changing_the_bot() {
        use super::{Bot, Engine, Shared, Store, bot_chat_thread, bot_thread, next_topic};
        use crate::{live, rt};
        use std::{cell::RefCell, rc::Rc};

        let _feed = live::lock_test_feed();
        let bot = Bot::new("Ada".into(), "A".into(), "codex".into(), "ask".into());
        let chat = bot_chat_thread(&bot);
        let id = chat.id;
        let mut group = bot_chat_thread(&bot);
        group.bot = None;
        let mut member = bot_thread(&bot, "A group topic".into());
        member.member_of = Some(group.id);
        let group_member = member.id;
        let mut state = Shared::new(Store::default());
        state.store.bots.push(bot.clone());
        state.store.threads.extend([chat, group, member]);
        let (topic, _) = next_topic(&mut state, id, &bot, 0);
        state.thread_mut(topic).unwrap().items.push(ChatItem::User("previous turn".into()));
        let shared = Rc::new(RefCell::new(state));
        let engine = rt::Model::new(Rc::new(|_| {}), |_| {}, |_| Engine {
            shared: shared.clone(), publishing: false, migrating_servers: Default::default(),
        });
        let mut patch = live::Patch::of(shared.borrow().thread(id).unwrap());
        patch.agent = "claude".into();
        patch.model = Some("sonnet".into());
        patch.effort = Some("high".into());
        patch.access = crate::threads::ACCESS_READ_ONLY.into();
        engine.update(|engine, cx| engine.patch(id, &serde_json::to_value(patch).unwrap(), cx).unwrap());

        let mut s = shared.borrow_mut();
        assert_eq!(s.store.bot(&bot.id).unwrap().access, "ask");
        assert_eq!(s.store.bot(&bot.id).unwrap().agent, "codex");
        assert!(!s.sync_private_topic(group_member));
        s.running.insert(topic);
        s.remote.steer.insert(topic);
        assert!(!s.can_steer(topic), "a queued message must wait for its new access level");
        s.running.remove(&topic);
        assert!(s.sync_private_topic(topic));
        assert!(!s.sync_private_topic(topic));
        assert!(s.thread(topic).unwrap().handoff_context().unwrap().contains("previous turn"));
        s.thread_mut(id).unwrap().group.as_mut().unwrap().new_topic = true;
        let (next, _) = next_topic(&mut s, id, &bot, 0);
        assert_ne!(topic, next);
        for id in [topic, next] {
            let t = s.thread(id).unwrap();
            assert_eq!((t.agent.as_str(), t.model.as_deref(), t.effort.as_deref(), t.access.as_str()),
                ("claude", Some("sonnet"), Some("high"), crate::threads::ACCESS_READ_ONLY));
        }
    }

    #[test]
    fn edited_bot_defaults_preserve_custom_private_chat_choices() {
        use super::{Bot, bot_chat_thread, update_private_chat_defaults};
        let old = Bot::new("Ada".into(), "A".into(), "codex".into(), "ask".into());
        let mut new = old.clone();
        new.agent = "claude".into();
        new.model = Some("sonnet".into());
        new.effort = Some("high".into());
        new.access = "edit".into();

        let mut chat = bot_chat_thread(&old);
        chat.access = crate::threads::ACCESS_READ_ONLY.into();
        update_private_chat_defaults(&mut chat, Some(&old), &new);
        assert_eq!(chat.access, crate::threads::ACCESS_READ_ONLY);
        assert_eq!((chat.agent, chat.model, chat.effort), (new.agent.clone(), new.model.clone(), new.effort.clone()));

        let mut chat = bot_chat_thread(&old);
        chat.model = Some("private".into());
        update_private_chat_defaults(&mut chat, Some(&old), &new);
        assert_eq!((chat.agent.as_str(), chat.model.as_deref(), chat.effort, chat.access), ("codex", Some("private"), None, new.access));
    }

    #[test]
    fn a_fresh_queued_prompt_cannot_steer_the_current_session() {
        use super::{PendingPrompt, Shared, Store, UserMessage};
        let mut s = Shared::new(Store::default());
        s.running.insert(7);
        s.remote.steer.insert(7);
        let fresh = PendingPrompt::new(UserMessage { fresh: true, ..Default::default() });
        let fresh_id = fresh.turn_id.clone();
        let queue = s.pending_prompts.entry(7).or_default();
        queue.push_back(fresh);
        queue.push_back(PendingPrompt::new("continue".into()));
        assert!(!s.can_steer(7));
        let pending = s.take_pending_prompt(7, &fresh_id).expect("the fresh prompt is still waiting");
        assert!(!pending.is_submitted());
        assert!(s.can_steer(7));
    }

    #[test]
    fn a_folder_merges_into_another_keeping_both_of_a_name() {
        let root = std::env::temp_dir().join(format!("codey-merge-{}", std::process::id()));
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("a.md"), "new").unwrap();
        std::fs::write(from.join("b.md"), "b").unwrap();
        std::fs::write(to.join("a.md"), "old").unwrap();
        merge_folder(&from, &to, 7);
        assert!(!from.exists());
        assert_eq!(std::fs::read_to_string(to.join("a.md")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(to.join("from-7").join("a.md")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(to.join("b.md")).unwrap(), "b");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_thread_of_its_own_becomes_the_chats_messages() {
        let items = vec![
            ChatItem::User("hi".into()),
            ChatItem::Assistant("hello".into()),
            ChatItem::TurnEnd { ms: None, at: Some(5), usage: None },
            ChatItem::User("and?".into()),
            ChatItem::Error("no credit".into()),
        ];
        let messages = chat_messages(&items, "b", 7, 9);
        let shape: Vec<(bool, &str, bool, u64, Option<u64>)> =
            messages.iter().map(|m| (m.from.is_some(), m.text.as_str(), m.error, m.at, m.thread)).collect();
        assert_eq!(
            shape,
            vec![
                (false, "hi", false, 5, None),
                (true, "hello", false, 5, Some(7)),
                (false, "and?", false, 9, None),
                (true, "no credit", true, 9, Some(7)),
            ]
        );
    }

    #[test]
    fn a_turn_answers_with_the_text_after_its_work() {
        let tool = ChatItem::Tool {
            id: "1".into(),
            title: "Read".into(),
            detail: None,
            path: None,
            output: None,
            status: crate::threads::ToolStatus::Done,
            code: None,
            images: Vec::new(),
        };
        let items = vec![
            ChatItem::User("old".into()),
            ChatItem::Assistant("old answer".into()),
            ChatItem::User("new".into()),
            ChatItem::Assistant("Let me look.".into()),
            tool.clone(),
            ChatItem::Assistant("Found it".into()),
            ChatItem::Assistant("twice".into()),
            ChatItem::TurnEnd { ms: None, at: None, usage: None },
        ];
        assert_eq!(turn_answer(&items), (Some("Found it\n\ntwice".into()), None));
        let items = vec![ChatItem::User("q".into()), ChatItem::Assistant("thinking aloud".into()), tool];
        assert_eq!(turn_answer(&items).0.as_deref(), Some("thinking aloud"));
        let items = vec![ChatItem::User("q".into()), ChatItem::Error("no credit".into())];
        assert_eq!(turn_answer(&items), (None, Some("no credit".into())));
    }

    #[test]
    fn remote_lru_evicts_oldest_idle_transcripts_and_keeps_metadata() {
        use super::{Shared, estimate_items_bytes};
        use crate::threads::{Store, Thread};
        let mut store = Store::default();
        let make = |id: u64, payload: &str| {
            let mut t = Thread::new(None, "codex".into(), "full".into());
            t.id = id;
            t.machine = Some("mini".into());
            t.items = vec![ChatItem::Assistant(payload.into())];
            t
        };
        store.threads.push(make(1, &"a".repeat(200)));
        store.threads.push(make(2, &"b".repeat(200)));
        store.threads.push(make(3, &"c".repeat(200)));
        store.threads.push(make(4, &"d".repeat(200)));

        let mut shared = Shared::new(store);
        for id in [1u64, 2, 3, 4] {
            let bytes = estimate_items_bytes(&shared.thread(id).unwrap().items);
            shared.touch_remote_lru(id, bytes);
        }
        // Protect oldest thread (1) as running, and thread (2) as last requested.
        shared.running.insert(1);
        shared.remote.last_requested = Some(2);

        let evicted = shared.evict_remote_transcripts(3, usize::MAX);
        assert_eq!(evicted, vec![3]);
        // Metadata stays in store.threads, items cleared, unloaded_remote recorded.
        let t3 = shared.thread(3).expect("metadata must remain");
        assert!(t3.items.is_empty());
        assert_eq!(shared.remote.unloaded.get(&3).map(|r| r.len), Some(1));
        assert!(!shared.thread(1).unwrap().items.is_empty());
        assert!(!shared.thread(2).unwrap().items.is_empty());
        assert!(!shared.thread(4).unwrap().items.is_empty());

        // Byte budget evicts thread 4 next, leaving protected 1 and 2 intact.
        let evicted = shared.evict_remote_transcripts(20, 400);
        assert_eq!(evicted, vec![4]);
        assert!(shared.is_remote_unloaded(4));
        assert!(!shared.thread(1).unwrap().items.is_empty());
        assert!(!shared.thread(2).unwrap().items.is_empty());
    }

    #[test]
    fn remote_reset_metadata_stays_in_memory_until_loaded_and_cleans_up_when_gone() {
        use super::{Engine, Shared};
        use crate::{live, rt, threads::{Store, Thread}};
        use std::{cell::RefCell, collections::HashSet, rc::Rc};
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async {
            let mut store = Store::default();
            store.ensure_workspaces("mbp");
            let spawner: rt::Spawner = Rc::new(|fut| {
                tokio::task::spawn_local(fut);
            });
            let engine = rt::Model::new(spawner, |_| {}, |_| Engine {
                shared: Rc::new(RefCell::new(Shared::new(store))),
                publishing: false,
                migrating_servers: HashSet::new(),
            });

            let mut remote = Thread::new(None, "codex".into(), "full".into());
            remote.id = 88_001;
            remote.title = "remote history".into();
            let items = vec![
                ChatItem::User("hello".into()),
                ChatItem::Assistant("world".into()),
            ];
            let hash = crate::sync::wire_content_hash(&items);

            // 1. Metadata-only reset update (`from = 2`, `items = []`) keeps thread in memory without marking unread.
            engine.update(|e, cx| {
                e.apply_update(
                    "mini".into(),
                    live::Update {
                        id: remote.id,
                        deleted: false,
                        meta: Some(remote.meta_clone()),
                        from: 2,
                        items: Vec::new(),
                        len: 2,
                        content: hash,
                        live: live::Live::default(),
                        more: false,
                    },
                    cx,
                );
            });
            engine.update(|e, _| {
                let s = e.s();
                let t = s.thread(remote.id).expect("metadata must be kept in memory");
                assert_eq!(t.title, "remote history");
                assert!(t.items.is_empty());
                assert!(s.is_remote_unloaded(remote.id));
                assert!(!s.remote.loading.contains(&remote.id));
                assert!(!s.unread.contains(&remote.id));
            });

            // 2. Full fetched transcript populates items without marking existing history unread.
            engine.update(|e, cx| {
                e.apply_update(
                    "mini".into(),
                    live::Update {
                        id: remote.id,
                        deleted: false,
                        meta: Some(remote.meta_clone()),
                        from: 0,
                        items: items.clone(),
                        len: 2,
                        content: hash,
                        live: live::Live::default(),
                        more: false,
                    },
                    cx,
                );
            });
            engine.update(|e, _| {
                let s = e.s();
                let t = s.thread(remote.id).unwrap();
                assert_eq!(t.items.len(), 2);
                assert!(!s.is_remote_unloaded(remote.id));
                assert!(!s.unread.contains(&remote.id));
                assert!(s.remote.lru.contains_key(&remote.id));
            });

            // 3. Another unloaded thread deleted on owner is removed by apply_listed.
            let mut gone = Thread::new(None, "codex".into(), "full".into());
            gone.id = 88_002;
            engine.update(|e, cx| {
                e.apply_update(
                    "mini".into(),
                    live::Update {
                        id: gone.id,
                        deleted: false,
                        meta: Some(gone.meta_clone()),
                        from: 1,
                        items: Vec::new(),
                        len: 1,
                        content: 42,
                        live: live::Live::default(),
                        more: false,
                    },
                    cx,
                );
                e.apply_listed(
                    "mini".into(),
                    vec![live::Listed { id: remote.id, len: 2, content: hash }],
                    cx,
                );
            });
            engine.update(|e, _| {
                let s = e.s();
                assert!(s.thread(remote.id).is_some());
                assert!(s.thread(gone.id).is_none());
                assert!(!s.is_remote_unloaded(gone.id));
            });
        });
    }

    #[test]
    fn is_visible_thread_matches_cross_device_visibility() {
        use super::{PendingPrompt, PromptState, RemoteTranscript, Shared};
        use crate::threads::{Store, Thread, UserMessage};
        use std::collections::VecDeque;

        let mut shared = Shared::new(Store::default());
        let mut empty = Thread::new(None, "antigravity".into(), "full".into());
        empty.id = 91_001;
        empty.title = "failed first turn".into();
        assert!(!shared.is_visible_thread(&empty));

        // Visible while a first prompt is queued or failed (retryable).
        shared.pending_prompts.insert(
            empty.id,
            VecDeque::from([PendingPrompt {
                turn_id: "t1".into(),
                message: UserMessage::from("hello"),
                state: PromptState::Failed("boom".into()),
            }]),
        );
        assert!(shared.is_visible_thread(&empty));
        shared.pending_prompts.remove(&empty.id);
        assert!(!shared.is_visible_thread(&empty));

        // Visible while running or when remote transcript is unloaded.
        shared.running.insert(empty.id);
        assert!(shared.is_visible_thread(&empty));
        shared.running.remove(&empty.id);

        shared.remote.unloaded.insert(empty.id, RemoteTranscript { len: 3, content: 99 });
        assert!(shared.is_visible_thread(&empty));
        shared.remote.unloaded.remove(&empty.id);

        // Bot chats stay visible even before messages.
        let mut bot = Thread::new(None, "claude".into(), "full".into());
        bot.id = 91_002;
        bot.bot = Some("bot_1".into());
        assert!(shared.is_visible_thread(&bot));
    }

    #[test]
    fn remote_bots_and_chats_mirror_and_unload_cleanly() {
        let _turn = crate::live::lock_test_feed();
        use super::{Bot, Engine, GroupMessage, Shared, bot_chat_thread, bot_thread};
        use crate::{
            live, rt, sync::Incoming,
            threads::{Store, Workspace},
        };
        use std::{cell::RefCell, collections::HashSet, rc::Rc};

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async {
            let mut store = Store::default();
            store.ensure_workspaces("mbp");
            let local_bot = Bot::new("Here".into(), "🤖".into(), "claude".into(), "edit".into());
            store.bots.push(local_bot.clone());
            let remote_ws = Workspace::new("Mini".into(), None, Some("mini".into()), Some("Mini".into()));
            store.workspaces.push(remote_ws.clone());

            let spawner: rt::Spawner = Rc::new(|fut| {
                tokio::task::spawn_local(fut);
            });
            let engine = rt::Model::new(spawner, |_| {}, |_| Engine {
                shared: Rc::new(RefCell::new(Shared::new(store))),
                publishing: false,
                migrating_servers: HashSet::new(),
            });

            // 1. Remote bots arrive via Incoming::Bots and map to the remote workspace.
            let mut remote_bot = Bot::new("Ada".into(), "🦊".into(), "codex".into(), "edit".into());
            remote_bot.workspace = Some(remote_ws.id.clone());
            engine.update(|e, cx| {
                e.apply_incoming(
                    Incoming::Bots { machine: "mini".into(), bots: vec![remote_bot.clone()], groups: Vec::new() },
                    cx,
                );
            });
            engine.update(|e, _| {
                let s = e.s();
                let mirrored = s.store.bot(&remote_bot.id).expect("remote bot mirrored");
                assert_eq!(mirrored.device.as_deref(), Some("mini"));
                assert_eq!(s.store.bot_workspace(mirrored).map(|w| w.id.as_str()), Some(remote_ws.id.as_str()));
            });

            // 2. Remote bot private chat and its active member thread mirror live with member_turn.
            let mut chat = bot_chat_thread(&remote_bot);
            chat.workspace = Some(remote_ws.id.clone());
            let mut member = bot_thread(&remote_bot, "topic".into());
            member.member_of = Some(chat.id);
            member.items = vec![
                ChatItem::User("inspect".into()),
                ChatItem::Tool {
                    id: "c1".into(),
                    title: "Read".into(),
                    detail: Some("src/main.rs".into()),
                    path: None,
                    code: None,
                    status: crate::threads::ToolStatus::Running,
                    output: None,
                    images: Vec::new(),
                },
            ];
            let member_hash = crate::sync::wire_content_hash(&member.items);
            chat.group.as_mut().unwrap().members.insert(remote_bot.id.clone(), member.id);
            chat.group.as_mut().unwrap().messages.push(GroupMessage::user("inspect".into(), Vec::new()));

            engine.update(|e, cx| {
                e.apply_update(
                    "mini".into(),
                    live::Update {
                        id: chat.id,
                        deleted: false,
                        meta: Some(chat.meta_clone()),
                        from: 0,
                        items: Vec::new(),
                        len: 0,
                        content: 0,
                        live: live::Live::default(),
                        more: false,
                    },
                    cx,
                );
                e.apply_update(
                    "mini".into(),
                    live::Update {
                        id: member.id,
                        deleted: false,
                        meta: Some(member.meta_clone()),
                        from: 0,
                        items: member.items.clone(),
                        len: member.items.len(),
                        content: member_hash,
                        live: live::Live {
                            running: true,
                            member_turn: Some(("turn_1".into(), 0)),
                            ..Default::default()
                        },
                        more: false,
                    },
                    cx,
                );
            });
            engine.update(|e, _| {
                let s = e.s();
                assert_eq!(s.group_busy(chat.id), vec![remote_bot.id.clone()]);
                assert_eq!(s.bot_active_turn(chat.id, &remote_bot.id), Some((member.id, 0..2)));
                // Hidden member threads never mark themselves unread.
                assert!(!s.unread.contains(&member.id));
            });

            // 3. When the remote bot posts a reply while nobody views the chat, the chat becomes unread.
            chat.group.as_mut().unwrap().messages.push(GroupMessage::bot(&remote_bot.id, "done".into(), false));
            engine.update(|e, cx| {
                e.apply_update(
                    "mini".into(),
                    live::Update {
                        id: chat.id,
                        deleted: false,
                        meta: Some(chat.meta_clone()),
                        from: 0,
                        items: Vec::new(),
                        len: 0,
                        content: 0,
                        live: live::Live::default(),
                        more: false,
                    },
                    cx,
                );
            });
            engine.update(|e, _| {
                assert!(e.s().unread.contains(&chat.id));
            });

            // 4. Disconnecting unloads remote bots, threads, and member_turns, keeping local bots intact.
            engine.update(|e, cx| e.unload_machine("mini", cx));
            engine.update(|e, _| {
                let s = e.s();
                assert!(s.store.bot(&local_bot.id).is_some());
                assert!(s.store.bot(&remote_bot.id).is_none());
                assert!(s.thread(chat.id).is_none());
                assert!(s.thread(member.id).is_none());
                assert!(!s.member_turns.contains_key(&member.id));
            });

            // 5. Remote RPC commands create, edit, open chat, and delete bots on their owning device.
            let local_ws_id = engine.update(|e, _| e.s().store.workspaces.iter().find(|w| w.device.is_none()).unwrap().id.clone());
            let created_id: String = engine.update(|e, cx| {
                let reply = e
                    .command(
                        "bots.create",
                        serde_json::json!({
                            "profile": { "name": "Ops", "avatar": "🛠️", "description": "Helper" },
                            "preferred_agent": null,
                            "access": "edit",
                            "workspace": local_ws_id,
                        }),
                        cx,
                    )
                    .unwrap();
                let bot: Bot = serde_json::from_value(reply["bot"].clone()).unwrap();
                assert_eq!(bot.name, "Ops");
                assert_eq!(bot.device, None);
                bot.id
            });
            engine.update(|e, cx| {
                let edited = e
                    .command(
                        "bots.edit_profile",
                        serde_json::json!({
                            "id": created_id,
                            "profile": { "name": "Ops2", "avatar": "🚀", "description": "Updated" },
                        }),
                        cx,
                    )
                    .unwrap();
                let bot: Bot = serde_json::from_value(edited["bot"].clone()).unwrap();
                assert_eq!(bot.name, "Ops2");

                let chat = e
                    .command("bots.chat", serde_json::json!({ "id": created_id }), cx)
                    .unwrap();
                let chat_id = chat["id"].as_u64().unwrap();
                assert!(e.s().thread(chat_id).is_some_and(|t| {
                    t.is_bot_chat()
                        && t.group.as_ref().is_some_and(|g| {
                            g.messages.len() == 1
                                && g.messages[0].from.as_deref() == Some(created_id.as_str())
                                && g.messages[0].text.contains("Ops2")
                                && g.messages[0].text.contains("Updated")
                        })
                }));
                // Opening again does not duplicate the greeting.
                let again = e
                    .command("bots.chat", serde_json::json!({ "id": created_id }), cx)
                    .unwrap();
                assert_eq!(again["id"].as_u64().unwrap(), chat_id);
                assert_eq!(e.s().thread(chat_id).unwrap().group.as_ref().unwrap().messages.len(), 1);

                e.command("bots.delete", serde_json::json!({ "id": created_id }), cx).unwrap();
                assert!(e.s().store.bot(&created_id).is_none());
                assert!(e.s().thread(chat_id).is_none());
            });
        });
    }

    #[test]
    fn private_bot_greeting_seeds_empty_chats_and_keeps_first_topic_clean() {
        use super::{Bot, GroupMessage, Shared, Store, bot_chat_thread, ensure_bot_greetings, next_topic};

        let mut bot = Bot::new("喝水提醒".into(), "🐝".into(), "claude".into(), "edit".into());
        bot.description = "提醒喝水".into();
        let chat = bot_chat_thread(&bot);
        let chat_id = chat.id;
        let mut store = Store::default();
        store.bots.push(bot.clone());
        store.threads.push(chat);

        assert!(ensure_bot_greetings(&mut store));
        assert!(!ensure_bot_greetings(&mut store));
        {
            let messages = &store.threads[0].group.as_ref().unwrap().messages;
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].from.as_deref(), Some(bot.id.as_str()));
            assert!(messages[0].text.contains("喝水提醒"));
            assert!(messages[0].text.contains("提醒喝水"));
        }

        store.threads[0]
            .group
            .as_mut()
            .unwrap()
            .messages
            .push(GroupMessage::user("每小时提醒我喝水".into(), Vec::new()));
        let mut state = Shared::new(store);
        let (topic_id, prompt) = next_topic(&mut state, chat_id, &bot, 0);
        assert_eq!(prompt, "每小时提醒我喝水");
        assert_eq!(state.thread(topic_id).unwrap().title, "喝水提醒 · 每小时提醒我喝水");
        assert_eq!(state.thread(chat_id).unwrap().group.as_ref().unwrap().topics[0].from, 0);
    }

    #[test]
    fn task_commands_crud_and_bind_to_bot_topic_thread() {
        let _turn = crate::live::lock_test_feed();
        use super::{Bot, Engine, Shared, Store, bot_chat_thread, next_topic};
        use crate::rt;
        use crate::tasks::{Owner, Target};
        use std::{cell::RefCell, collections::HashSet, rc::Rc};

        let mut bot = Bot::new("喝水提醒".into(), "🐝".into(), "claude".into(), "edit".into());
        bot.description = "提醒喝水".into();
        let chat = bot_chat_thread(&bot);
        let chat_id = chat.id;
        let mut ro_thread = crate::threads::Thread::new(None, "claude".into(), crate::threads::ACCESS_READ_ONLY.into());
        ro_thread.id = chat_id + 100;
        let ro_id = ro_thread.id;

        let mut store = Store::default();
        store.bots.push(bot.clone());
        store.threads.push(chat);
        store.threads.push(ro_thread);

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async move {
            let spawner: rt::Spawner = Rc::new(|fut| {
                tokio::task::spawn_local(fut);
            });
            let engine = rt::Model::new(spawner, |_| {}, |_| Engine {
                shared: Rc::new(RefCell::new(Shared::new(store))),
                publishing: false,
                migrating_servers: HashSet::new(),
            });
            let topic_id = engine.update(|e, _| {
                let mut s = e.sm();
                next_topic(&mut s, chat_id, &bot, 0).0
            });

            let access = engine
                .update(|e, cx| e.command("threads.access", serde_json::json!({ "id": ro_id }), cx))
                .unwrap();
            assert_eq!(access["access"], crate::threads::ACCESS_READ_ONLY);

            let created = engine.update(|e, cx| {
                e.command(
                    "tasks.create",
                    serde_json::json!({
                        "thread": topic_id,
                        "title": "喝水提醒",
                        "prompt": "提醒用户喝水",
                        "schedule_kind": "every",
                        "schedule_expr": "5m",
                    }),
                    cx,
                )
                .unwrap()
            });
            let task_id = created["id"].as_str().unwrap().to_string();
            assert_eq!(created["title"], "喝水提醒");
            assert_eq!(created["enabled"], true);
            assert!(created["next_run_at"].as_i64().is_some());
            assert_eq!(
                serde_json::from_value::<Target>(created["target"].clone()).unwrap(),
                Target::Bot(bot.id.clone())
            );
            assert_eq!(
                serde_json::from_value::<Owner>(created["owner"].clone()).unwrap(),
                Owner::Bot(bot.id.clone())
            );

            // Scoped list from the bot's topic thread returns this task; another thread's scoped list does not.
            engine.update(|e, cx| {
                let bot_tasks = e
                    .command("tasks.list", serde_json::json!({ "thread": topic_id }), cx)
                    .unwrap();
                assert_eq!(bot_tasks.as_array().unwrap().len(), 1);
                let ro_tasks = e
                    .command("tasks.list", serde_json::json!({ "thread": ro_id }), cx)
                    .unwrap();
                assert_eq!(ro_tasks.as_array().unwrap().len(), 0);
                let all_tasks = e
                    .command("tasks.list", serde_json::json!({ "thread": ro_id, "all": true }), cx)
                    .unwrap();
                assert_eq!(all_tasks.as_array().unwrap().len(), 1);

                // Read-only thread cannot mutate tasks.
                let denied = e.command(
                    "tasks.create",
                    serde_json::json!({
                        "thread": ro_id,
                        "title": "blocked",
                        "prompt": "nope",
                        "schedule_kind": "every",
                        "schedule_expr": "10m",
                    }),
                    cx,
                );
                assert!(denied.is_err());

                // Update schedule and pause.
                let updated = e
                    .command(
                        "tasks.update",
                        serde_json::json!({
                            "thread": topic_id,
                            "id": task_id,
                            "schedule_expr": "15m",
                            "enabled": false,
                        }),
                        cx,
                    )
                    .unwrap();
                assert_eq!(updated["schedule"]["expr"], "15m");
                assert_eq!(updated["enabled"], false);
                assert!(updated["next_run_at"].is_null());

                // Delete.
                e.command("tasks.delete", serde_json::json!({ "thread": topic_id, "id": task_id }), cx)
                    .unwrap();
                let after = e
                    .command("tasks.list", serde_json::json!({ "all": true }), cx)
                    .unwrap();
                assert!(after.as_array().unwrap().is_empty());
            });
        });
    }

    #[test]
    fn remote_tasks_mirror_for_overview_and_settings_without_reexporting() {
        use std::cell::RefCell;
        use std::collections::HashSet;
        use std::path::PathBuf;
        use std::rc::Rc;
        use super::{Engine, Shared};
        use crate::rt;
        use crate::sync::Incoming;
        use crate::tasks::{self, ScheduledTask, Target};
        use crate::threads::{Store, Thread};

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async {
            let mut store = Store::default();
            let mut remote_thread = Thread::new(None, "antigravity".into(), "full".into());
            remote_thread.id = 4242;
            remote_thread.machine = Some("mini".into());
            remote_thread.machine_name = Some("mini".into());
            remote_thread.project = Some(PathBuf::from("/Users/mini/work"));
            store.threads.push(remote_thread.clone());

            let spawner: rt::Spawner = Rc::new(|fut| {
                tokio::task::spawn_local(fut);
            });
            let engine = rt::Model::new(spawner, |_| {}, |_| Engine {
                shared: Rc::new(RefCell::new(Shared::new(store))),
                publishing: false,
                migrating_servers: HashSet::new(),
            });

            // Simulate a legacy remote `tasks.list` payload without `context`.
            let mut remote_task = ScheduledTask::new(
                "Joke every 5m".into(),
                "Tell a joke".into(),
                tasks::Schedule::every(300),
                Target::Thread(4242),
                tasks::RunContext::default(),
            );
            remote_task.id = "task_mini_1".into();

            engine.update(|e, cx| {
                e.apply_incoming(
                    Incoming::Tasks {
                        machine: "mini".into(),
                        name: "mini".into(),
                        tasks: vec![remote_task.clone()],
                    },
                    cx,
                );
            });

            // 1. Mirrored task is present, tagged with `mini`, backfilled from the remote thread,
            //    and concerns the remote thread (so thread overview & Settings → mini both show it).
            engine.update(|e, cx| {
                {
                    let s = e.s();
                    assert_eq!(s.store.tasks.len(), 1);
                    let mirrored = &s.store.tasks[0];
                    assert_eq!(mirrored.device.as_deref(), Some("mini"));
                    assert_eq!(mirrored.context.machine.as_deref(), Some("mini"));
                    assert_eq!(mirrored.context.agent, "antigravity");
                    assert_eq!(mirrored.context.project.as_deref(), Some(std::path::Path::new("/Users/mini/work")));
                    assert!(mirrored.concerns(&remote_thread));
                }

                // 2. Local `tasks.list` never re-exports mirrored remote tasks (no ping-pong loop).
                let local_list = e
                    .command("tasks.list", serde_json::json!({ "all": true }), cx)
                    .unwrap();
                assert!(local_list.as_array().unwrap().is_empty());

                // 3. Disconnecting `mini` drops its mirrored tasks cleanly.
                e.unload_machine("mini", cx);
                assert!(e.s().store.tasks.is_empty());
            });
        });
    }

    #[test]
    fn shared_is_idle_tracks_only_local_work() {
        use super::{BackgroundTask, Shared, Store, Thread};
        let mut store = Store::default();
        let local = Thread::new(None, "codex".into(), "ask".into());
        let local_id = local.id;
        let mut remote = Thread::new(None, "codex".into(), "ask".into());
        remote.machine = Some("mini".into());
        let remote_id = remote.id;
        store.threads.push(local);
        store.threads.push(remote);

        let mut s = Shared::new(store);
        assert!(s.is_idle());

        // Remote running thread does not block local idle.
        s.running.insert(remote_id);
        assert!(s.is_idle());

        // Local running thread blocks idle.
        s.running.insert(local_id);
        assert!(!s.is_idle());
        s.running.remove(&local_id);
        assert!(s.is_idle());

        // Local running background task blocks idle; ended one does not.
        let bg: BackgroundTask = serde_json::from_value(serde_json::json!({
            "id": "bg1",
            "kind": "shell",
            "label": "build",
            "status": "running",
        }))
        .unwrap();
        s.scheduler.tasks.insert(local_id, vec![bg]);
        assert!(!s.is_idle());
        s.scheduler.tasks.get_mut(&local_id).unwrap()[0].status = "completed".into();
        s.scheduler.tasks.get_mut(&local_id).unwrap()[0].ended_at = Some(2);
        assert!(s.is_idle());
    }

    #[test]
    fn auto_archive_sweep_respects_all_guards_and_unarchives_on_enqueue() {
        use std::{cell::RefCell, collections::HashSet, rc::Rc};
        use super::{ChatItem, Engine, Shared, Store, Target, Thread, UserMessage, View, rt};
        use crate::tasks::{Kind, RunContext, Schedule, ScheduledTask};

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&runtime, async {
            let now: u64 = 1_800_000_000;
            let four_days_ago = now - 4 * 86_400;
            let one_day_ago = now - 86_400;

            let make_thread = |updated_at: u64| {
                let mut t = Thread::new(None, "claude".into(), "full".into());
                t.updated_at = updated_at;
                t.items.push(ChatItem::User("hello".into()));
                t.items.push(ChatItem::TurnEnd { at: Some(updated_at), ms: None, usage: None });
                t
            };

            let old_idle = make_thread(four_days_ago);
            let old_idle_id = old_idle.id;

            let recent = make_thread(one_day_ago);
            let recent_id = recent.id;

            let mut exempt = make_thread(four_days_ago);
            exempt.auto_archive_exempt = true;
            let exempt_id = exempt.id;

            let running = make_thread(four_days_ago);
            let running_id = running.id;

            let shown = make_thread(four_days_ago);
            let shown_id = shown.id;

            let mut approval = make_thread(four_days_ago);
            approval.items.push(ChatItem::Approval {
                request_id: "req-1".into(),
                title: "Approve".into(),
                detail: None,
                options: Vec::new(),
                decision: None,
            });
            let approval_id = approval.id;

            let task_bound = make_thread(four_days_ago);
            let task_bound_id = task_bound.id;

            let mut store = Store::default();
            store.auto_archive_days = Some(3);
            store.threads = vec![old_idle, recent, exempt, running, shown, approval, task_bound];
            store.tasks.push(ScheduledTask::new(
                "keep alive".into(),
                "ping".into(),
                Schedule { kind: Kind::Every, expr: "1h".into(), timezone: String::new() },
                Target::Thread(task_bound_id),
                RunContext::default(),
            ));

            let mut shared = Shared::new(store);
            shared.running.insert(running_id);
            let mut view = View::new(Rc::new(()), None);
            view.active = Some(shown_id);
            shared.ui.views_mut().insert(1, view);

            let spawner: rt::Spawner = Rc::new(|fut| {
                tokio::task::spawn_local(fut);
            });
            let engine = rt::Model::new(spawner, |_| {}, |_| Engine {
                shared: Rc::new(RefCell::new(shared)),
                publishing: false,
                migrating_servers: HashSet::new(),
            });

            let archived = engine.update(|e, cx| e.sweep_auto_archive_at(now, cx));
            assert_eq!(archived, vec![old_idle_id]);

            engine.update(|e, _| {
                let s = e.s();
                let t = s.thread(old_idle_id).unwrap();
                assert!(t.settled);
                assert_eq!(t.settled_at, Some(four_days_ago));
                for id in [recent_id, exempt_id, running_id, shown_id, approval_id, task_bound_id] {
                    assert!(!s.thread(id).unwrap().settled, "thread {id} should not be auto-archived");
                }
            });

            // Sending a message with `compact_first: true` to an archived thread
            // unarchives it and queues `/compact` atomically before the message.
            engine.update(|e, cx| {
                // Keep thread marked running so dispatch_prompt doesn't spawn an external agl process.
                e.sm().running.insert(old_idle_id);
                let msg = UserMessage {
                    text: "continue work".into(),
                    compact_first: true,
                    ..Default::default()
                };
                e.enqueue(old_idle_id, msg, cx);
                let s = e.s();
                let t = s.thread(old_idle_id).unwrap();
                assert!(!t.settled);
                assert_eq!(t.settled_at, None);
                assert!(!t.auto_archive_exempt);
                let queue = s.pending_prompts.get(&old_idle_id).unwrap();
                assert_eq!(queue.len(), 2);
                assert_eq!(queue[0].message.text, "/compact");
                assert_eq!(queue[1].message.text, "continue work");
                assert!(!queue[1].message.compact_first);
            });
        });
    }

    #[test]
    fn proactive_idle_compaction_triggers_once_in_pre_expiry_window() {
        use std::{cell::RefCell, collections::HashSet, rc::Rc};
        use super::{ChatItem, Engine, Shared, Store, Thread, rt};
        use crate::threads::{ContextUsage, IdleCompaction};

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&runtime, async {
            let ended_at: u64 = 1_800_000_000;
            let expires_at = ended_at + 3600;

            let mut claude = Thread::new(None, "claude".into(), "full".into());
            claude.updated_at = ended_at;
            claude.context = Some(ContextUsage { tokens: 260_000, window: Some(1_000_000), cache_ttl_secs: Some(3600) });
            claude.items.push(ChatItem::User("big task".into()));
            claude.items.push(ChatItem::TurnEnd { at: Some(ended_at), ms: None, usage: None });
            let claude_id = claude.id;

            let mut codex = Thread::new(None, "codex".into(), "full".into());
            codex.updated_at = ended_at;
            codex.context = Some(ContextUsage { tokens: 260_000, window: Some(1_000_000), cache_ttl_secs: Some(3600) });
            codex.items.push(ChatItem::User("big task".into()));
            codex.items.push(ChatItem::TurnEnd { at: Some(ended_at), ms: None, usage: None });

            let mut store = Store::default();
            store.idle_compaction = IdleCompaction::BeforeCacheExpires;
            store.threads = vec![claude, codex];

            let spawner: rt::Spawner = Rc::new(|fut| {
                tokio::task::spawn_local(fut);
            });
            let engine = rt::Model::new(spawner, |_| {}, |_| Engine {
                shared: Rc::new(RefCell::new(Shared::new(store))),
                publishing: false,
                migrating_servers: HashSet::new(),
            });

            // Before the 2-minute lead window: nothing runs.
            assert!(engine.update(|e, cx| e.sweep_idle_compaction_at(expires_at - 180, cx)).is_empty());

            // Inside the window: only Claude compacts, and only once per turn.
            let compacted = engine.update(|e, cx| e.sweep_idle_compaction_at(expires_at - 60, cx));
            assert_eq!(compacted, vec![claude_id]);
            assert!(engine.update(|e, cx| e.sweep_idle_compaction_at(expires_at - 30, cx)).is_empty());

            engine.update(|e, _| {
                let s = e.s();
                let queue = s.pending_prompts.get(&claude_id).unwrap();
                assert_eq!(queue.len(), 1);
                assert_eq!(queue[0].message.text, "/compact");
            });
        });
    }
}
