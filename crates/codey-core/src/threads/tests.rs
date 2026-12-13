//! Unit tests for threads, worktrees, handoffs, context usage, and workspaces.

use super::*;

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn a_prompt_reads_back_as_the_message_sent() {
        let plain = UserMessage::from("hi");
        assert_eq!(UserMessage::from_prompt(&plain.prompt()), plain);

        let attached = UserMessage { text: "look\n\nat this".into(), images: vec!["/tmp/a.png".into(), "/tmp/b.png".into()], ..Default::default() };
        assert_eq!(UserMessage::from_prompt(&attached.prompt()), attached);

        let only = UserMessage { text: String::new(), images: vec!["/tmp/report.pdf".into()], ..Default::default() };
        assert_eq!(UserMessage::from_prompt(&only.prompt()), only);

        let prefixed = format!(
            "<codey-devices>\nyou may reach mbp\n</codey-devices>\n\nContext handoff: …\n<transcript>\nUser: x\n</transcript>\n\n{}",
            attached.prompt()
        );
        assert_eq!(UserMessage::from_prompt(&prefixed), attached);
    }

    #[test]
    fn plan_updates_in_place_within_a_turn() {
        let mut thread = Thread::new(None, "claude".into(), "full".into());
        thread.items.push(ChatItem::User("go".into()));
        for status in ["pending", "completed"] {
            thread.apply(AgentEvent::Plan {
                entries: serde_json::json!([{"content": "step", "status": status}]),
            });
        }
        let plans: Vec<_> = thread.items.iter().filter(|i| matches!(i, ChatItem::Plan(_))).collect();
        assert_eq!(plans.len(), 1);
        assert!(matches!(plans[0], ChatItem::Plan(e) if e[0].status == "completed"));
    }
}

#[cfg(test)]
mod cua_tests {
    use super::*;

    #[test]
    fn cua_calls_use_their_title_and_keep_their_code() {
        let mut thread = Thread::new(None, "codex".into(), "full".into());
        thread.apply(AgentEvent::ToolStart {
            call_id: "c1".into(),
            name: "cua_repl.js".into(),
            input: serde_json::json!({"code": "await cua.createBrowserTab(\"1\", url)", "title": "Open example.com"}),
        });
        let ChatItem::Tool { title, detail, code, .. } = &thread.items[0] else { panic!() };
        assert_eq!(title, "Browser");
        assert_eq!(detail.as_deref(), Some("Open example.com"));
        assert!(code.as_deref().unwrap().contains("createBrowserTab"));
    }

    #[test]
    fn acp_and_antigravity_tool_calls_normalize_cleanly() {
        // Antigravity read_file with PascalCase `Path` and "File <path>" title.
        let (title, detail, path) = describe_tool(
            "File src/agent_panel.rs",
            &serde_json::json!({"Path": "/repo/src/agent_panel.rs", "StartLine": 1}),
        );
        assert_eq!(title, "Read");
        assert_eq!(detail.as_deref(), Some("/repo/src/agent_panel.rs"));
        assert_eq!(path.as_deref(), Some(std::path::Path::new("/repo/src/agent_panel.rs")));

        // Image read becomes View image.
        let (title, detail, _) = describe_tool(
            "File ../../.codey/images/paste-1.png",
            &serde_json::json!({}),
        );
        assert_eq!(title, "View image");
        assert_eq!(detail.as_deref(), Some("../../.codey/images/paste-1.png"));

        // Edit with "File <path>" title and Replacement/Target keys becomes Edit.
        let (title, detail, _) = describe_tool(
            "File src/themes.rs",
            &serde_json::json!({"Path": "src/themes.rs", "Target": "a", "Replacement": "b"}),
        );
        assert_eq!(title, "Edit");
        assert_eq!(detail.as_deref(), Some("src/themes.rs"));

        // Bare "Read" with ACP `locations` fallback still gets its path.
        let (title, detail, path) = describe_tool(
            "read",
            &serde_json::json!({"kind": "read", "locations": [{"path": "src/style.rs"}]}),
        );
        assert_eq!(title, "Read");
        assert_eq!(detail.as_deref(), Some("src/style.rs"));
        assert_eq!(path.as_deref(), Some(std::path::Path::new("src/style.rs")));

        // Antigravity run_command with CommandLine and raw command title.
        let (title, detail, _) = describe_tool(
            "rg -n \"secondary\" src/style.rs",
            &serde_json::json!({"CommandLine": "rg -n \"secondary\" src/style.rs"}),
        );
        assert_eq!(title, "Run");
        assert_eq!(detail.as_deref(), Some("rg -n \"secondary\" src/style.rs"));

        // Raw shell command title even when rawInput is empty.
        let (title, detail, _) = describe_tool(
            "rg -n -B 35 \"render_bot_composer_box\" src/agent_panel.rs",
            &serde_json::json!({}),
        );
        assert_eq!(title, "Run");
        assert_eq!(
            detail.as_deref(),
            Some("rg -n -B 35 \"render_bot_composer_box\" src/agent_panel.rs"),
        );

        // Generic ACP tool title "Run manage_task" is not misclassified as shell Run.
        let (title, _, _) = describe_tool("Run manage_task", &serde_json::json!({"Action": "list"}));
        assert_eq!(title, "Run manage_task");

        // search_web maps to Web rather than Search.
        let (title, detail, _) = describe_tool("search_web", &serde_json::json!({"query": "gpui list"}));
        assert_eq!(title, "Web");
        assert_eq!(detail.as_deref(), Some("gpui list"));

        // update_steps maps to Update todos.
        let (title, _, _) = describe_tool("update_steps", &serde_json::json!({"steps": []}));
        assert_eq!(title, "Update todos");
    }

    #[test]
    fn remote_enabled_agents_inherit_until_customized_per_device() {
        let mut store = Store::default();
        assert!(store.is_agent_enabled_for(None, "codex"));
        assert!(store.is_agent_enabled_for(Some("mini"), "codex"));
        assert!(!store.is_agent_enabled_for(Some("mini"), "antigravity"));

        // Enabling on mini does not affect local or other untouched devices.
        store.set_agent_enabled_for(Some("mini"), "antigravity", true);
        assert!(store.is_agent_enabled_for(Some("mini"), "antigravity"));
        assert!(store.is_agent_enabled_for(Some("mini"), "codex"));
        assert!(!store.is_agent_enabled_for(None, "antigravity"));
        assert!(!store.is_agent_enabled_for(Some("alius"), "antigravity"));

        // Disabling on mini keeps codex enabled locally.
        store.set_agent_enabled_for(Some("mini"), "codex", false);
        assert!(!store.is_agent_enabled_for(Some("mini"), "codex"));
        assert!(store.is_agent_enabled_for(None, "codex"));

        // Changing local still propagates to untouched devices (alius), not mini.
        store.set_agent_enabled_for(None, "gemini", true);
        assert!(store.is_agent_enabled_for(Some("alius"), "gemini"));
        assert!(!store.is_agent_enabled_for(Some("mini"), "gemini"));
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::*;

    fn turn(thread: &mut Thread, user: &str, reply: &str) {
        thread.items.push(ChatItem::User(user.into()));
        thread.apply(AgentEvent::TextDelta { text: reply.into(), phase: None });
        thread.apply(AgentEvent::TurnEnded {
            turn_id: "t".into(),
            outcome: "completed".into(),
            error: None,
            usage: None,
            timing: None,
            text: None,
        });
    }

    #[test]
    fn each_agent_gets_only_what_it_missed() {
        let mut thread = Thread::new(None, "codex".into(), "full".into());
        assert!(thread.handoff_context().is_none());
        turn(&mut thread, "hi", "hello from codex");

        thread.switch("claude".into(), None, "GPT".into(), "Claude".into());
        let context = thread.handoff_context().unwrap();
        assert!(context.contains("User: hi") && context.contains("hello from codex"));
        turn(&mut thread, "and you?", "hello from claude");
        assert!(thread.handoff_context().is_none());

        thread.switch("codex".into(), None, "Claude".into(), "GPT".into());
        let context = thread.handoff_context().unwrap();
        assert!(!context.contains("User: hi"), "codex already saw the first turn");
        assert!(context.contains("hello from claude"));
    }

    #[test]
    fn a_fresh_prompt_starts_new_named_sessions_for_every_agent() {
        let mut thread = Thread::new(None, "codex".into(), "full".into());
        let original = thread.session_name(None);
        turn(&mut thread, "obsolete request", "obsolete answer");
        let fresh = thread.session_name(Some("scheduled-1"));
        assert_ne!(fresh, original);
        thread.session_epoch = Some("scheduled-1".into());
        thread.items.push(ChatItem::User(UserMessage { text: "new task".into(), fresh: true, ..Default::default() }));
        let mut restored: Thread = serde_json::from_value(serde_json::to_value(&thread).unwrap()).unwrap();
        assert_eq!(restored.session_name(None), fresh);
        restored.switch("new agent".into(), None, "Codex".into(), "New".into());
        let context = restored.handoff_context().unwrap();
        assert!(context.contains("new task") && !context.contains("obsolete"));
        restored.switch("codex".into(), None, "New".into(), "Codex".into());
        assert_eq!(restored.session_name(None), fresh);
    }

}


#[cfg(test)]
mod worktree_plan_tests {
    use super::*;

    #[test]
    fn uses_the_remote_windows_repository_name_with_either_separator() {
        for repo in [r"C:\dev\project", "C:/dev/project"] {
            let git = crate::git::ProjectGit {
                repo: repo.into(),
                worktrees: r"C:\cache\worktrees\project".into(),
                shared_worktrees: Some(r"C:\cache\worktrees".into()),
                path_separator: '\\',
                branch: None,
                branches: Vec::new(),
            };
            let worktree = Worktree::from_project(&git, 23, "fix");
            assert_eq!(worktree.path.to_string_lossy(), format!(r"C:\cache\worktrees\{}\project", worktree.id));
        }
    }

    #[test]
    fn names_the_branch_after_the_title() {
        let root = std::env::temp_dir().join(format!("codey-wt-plan-{}", uuid::Uuid::new_v4()));
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
        let src = src.canonicalize().unwrap();
        let plan = Worktree::plan(&src, 1_700_000_123_456, "Fix the Login bug!").unwrap();
        assert!(plan.id.starts_with("wt_"));
        assert_eq!(plan.branch, format!("codey/fix-the-login-bug-{}", &plan.id[plan.id.len() - 6..]));
        assert!(plan.validate_on_host(&src).is_ok());
        // In the worktrees folder by its id, then its repository's folder.
        assert_eq!(plan.path, crate::paths::worktree_checkout(&plan.id, &plan.repo));
        // A request naming another branch, folder or id is refused.
        let mut forged = plan.clone();
        forged.branch = "main".into();
        assert!(forged.validate_on_host(&src).is_err());
        let mut forged = plan.clone();
        forged.path = std::env::temp_dir();
        assert!(forged.validate_on_host(&src).is_err());
        let mut forged = plan.clone();
        forged.id = "wt_../../etc".into();
        assert!(forged.validate_on_host(&src).is_err());
        // One made before worktrees had ids, named by its thread, still is
        // Codey's, with an id given later or not.
        let mut old = plan.clone();
        old.path = crate::paths::worktree_dir(&old.repo, 1_700_000_123_456);
        old.branch = "codey/fix-the-login-bug-123456".into();
        assert!(old.validate_on_host(&src).is_ok());
        old.id = String::new();
        assert!(old.validate_on_host(&src).is_ok());
        old.branch = "codey/fix-the-login-bug-654321".into();
        assert!(old.validate_on_host(&src).is_err());
        // A project below the repository's top maps to the same folder in the worktree.
        assert_eq!(plan.dir_for(&src), plan.path.join("src"));
        let plan = Worktree::plan(&src, 42, "修一下登录").unwrap();
        assert_eq!(plan.branch, format!("codey/worktree-{}", &plan.id[plan.id.len() - 6..]));
        // A device from before worktrees had ids gets one by the thread's id.
        let mut git = crate::git::ProjectGit::read(&src).unwrap();
        assert_eq!(git.worktrees, crate::paths::worktree_dir(&git.repo, 0).parent().unwrap());
        git.shared_worktrees = None;
        let old = Worktree::from_project(&git, 1_700_000_123_456, "Fix it");
        assert_eq!(old.branch, "codey/fix-it-123456");
        assert_eq!(old.path, crate::paths::worktree_dir(&old.repo, 1_700_000_123_456));
        assert!(old.validate_on_host(&src).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod provider_error_tests {
    use super::provider_error;

    #[test]
    fn spots_provider_errors_passed_off_as_answers() {
        let omp = r#"400 {"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."},"request_id":"req_1"} raw-http-request=/Users/x/.omp/logs/a.json"#;
        assert_eq!(
            provider_error(omp).as_deref(),
            Some("Your credit balance is too low to access the Anthropic API. (400)")
        );
        let claude = r#"API Error: 529 {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
        assert_eq!(provider_error(claude).as_deref(), Some("Overloaded (529)"));
        // Answers that merely contain JSON are left alone.
        assert_eq!(provider_error(r#"Here is the config: {"error": {"message": "x"}}"#), None);
        assert_eq!(provider_error(r#"{"name": "codey"}"#), None);
        assert_eq!(provider_error("All done."), None);
    }
}

#[cfg(test)]
mod project_tests {
    use super::*;

    #[test]
    fn a_removed_project_stays_off_the_list_until_it_is_added_again() {
        let folder = PathBuf::from("/Users/me/code/api-server");
        let mut ws = Workspace::new("mbp".into(), None, None, None);
        ws.add_project(&folder);
        ws.project_names.insert(folder.clone(), "Billing API".into());
        ws.remove_project(&folder);
        assert!(ws.removed(&folder) && ws.projects.is_empty() && ws.project_names.is_empty());
        ws.add_project(&folder);
        ws.add_project(&folder);
        assert!(!ws.removed(&folder));
        assert_eq!(ws.projects, vec![folder]);
    }

    #[test]
    fn this_devices_name_for_a_folder_wins() {
        let folder = PathBuf::from("/Users/me/code/api-server");
        let mut store = Store::default();
        let mut here = Workspace::new("mbp".into(), None, None, None);
        here.project_names.insert(folder.clone(), "Billing API".into());
        let mut there = Workspace::new("mini".into(), None, Some("dev1".into()), None);
        there.project_names.insert(folder.clone(), "Mini's API".into());
        there.project_names.insert(PathBuf::from("/srv/site"), "Site".into());
        store.workspaces = vec![here, there];
        let names = store.project_names();
        assert_eq!(names[&folder], "Billing API");
        assert_eq!(names[std::path::Path::new("/srv/site")], "Site");
        assert_eq!(folder_label(&folder), "api-server");
    }
}

#[cfg(test)]
mod workspace_tests {
    #[test]
    fn every_device_keeps_a_workspace() {
        let mut a = super::Workspace::new("a".into(), None, None, None);
        a.id = "a".into();
        let mut b = super::Workspace::new("b".into(), None, None, None);
        b.id = "b".into();
        let mut m = super::Workspace::new("m".into(), None, Some("mini".into()), None);
        m.id = "m".into();
        let all = vec![a, b.clone(), m];
        assert!(super::Workspace::deletable(&all, "a"));
        assert!(!super::Workspace::deletable(&all, "m"));
        let left: Vec<_> = all.into_iter().filter(|w| w.id != "a").collect();
        assert!(!super::Workspace::deletable(&left, "b"));
        // A server's only workspace can go: nothing else keeps it.
        let mut s = super::Workspace::new("s".into(), None, Some("ssh:1".into()), None);
        s.id = "s".into();
        assert!(super::Workspace::deletable(&[left[0].clone(), s], "s"));
    }

    use super::*;

    fn thread(machine: Option<&str>, workspace: Option<&str>) -> Thread {
        let mut t = Thread::new(None, "codex".into(), "full".into());
        t.machine = machine.map(str::to_string);
        t.machine_name = machine.map(|m| format!("{m}-name"));
        t.workspace = workspace.map(str::to_string);
        t
    }

    #[test]
    fn threads_from_before_workspaces_land_in_one_per_device() {
        let mut store = Store {
            projects: vec!["/code/a".into()],
            threads: vec![thread(None, None), thread(Some("mini"), None)],
            machine: Some("mini".into()),
            ..Default::default()
        };
        store.ensure_workspaces("mbp");
        assert_eq!(store.workspaces.len(), 2);
        let local = &store.workspaces[0];
        assert_eq!((local.title.as_str(), local.device.as_deref()), ("mbp", None));
        assert_eq!(local.projects, vec![PathBuf::from("/code/a")]);
        assert_eq!(store.workspaces[1].title, "mini-name");
        // It opens where new threads last ran.
        assert_eq!(store.active_workspace().unwrap().device.as_deref(), Some("mini"));
        // Running it again changes nothing.
        let before = store.workspaces.clone();
        store.ensure_workspaces("mbp");
        assert_eq!(store.workspaces, before);
    }

    #[test]
    fn a_thread_shows_in_the_workspace_it_names_on_its_device() {
        let mut store = Store::default();
        store.ensure_workspaces("mbp");
        let first = store.workspaces[0].id.clone();
        let second = Workspace::new("client".into(), None, None, None);
        let second_id = second.id.clone();
        store.workspaces.push(second);
        let mounted = Workspace::new("mini".into(), None, Some("mini".into()), None);
        let mounted_id = mounted.id.clone();
        store.workspaces.push(mounted);

        assert_eq!(store.workspace_of(&thread(None, None)).unwrap().id, first);
        assert_eq!(store.workspace_of(&thread(None, Some(&second_id))).unwrap().id, second_id);
        // A workspace of another device does not take a local thread.
        assert_eq!(store.workspace_of(&thread(None, Some(&mounted_id))).unwrap().id, first);
        // An unknown id falls back to its device's first workspace.
        assert_eq!(store.workspace_of(&thread(Some("mini"), Some("gone"))).unwrap().id, mounted_id);
        assert!(store.workspace_of(&thread(Some("other"), None)).is_none());
    }

    #[test]
    fn a_workspaces_tabs_hold_its_own_threads_only() {
        let mut store = Store::default();
        store.ensure_workspaces("mini");
        let here = store.workspaces[0].id.clone();
        let mbp = Workspace::new("mbp".into(), None, Some("mbp".into()), None);
        let mbp_id = mbp.id.clone();
        store.workspaces.push(mbp);
        let (mut mine, mut theirs) = (thread(None, None), thread(Some("mbp"), None));
        (mine.id, theirs.id) = (1, 2);
        store.threads = vec![mine, theirs];
        // A tab of mbp's thread strayed into this machine's row; 3 is not synced yet.
        store.tabs = vec![
            crate::chat_tabs::TabSet { project: None, workspace: Some(here), tabs: vec![Some(1), Some(2), None], active: 2 },
            crate::chat_tabs::TabSet { project: None, workspace: Some(mbp_id), tabs: vec![Some(2), Some(3)], active: 0 },
        ];
        store.drop_foreign_tabs();
        assert_eq!((store.tabs[0].tabs.clone(), store.tabs[0].active), (vec![Some(1), None], 1));
        assert_eq!(store.tabs[1].tabs, [Some(2), Some(3)]);
    }

    #[test]
    fn older_tabs_restore_only_chats_the_desktop_can_open() {
        use crate::{bots::Chat, chat_tabs::TabSet};
        let mut store = Store::default();
        let mut private = thread(None, None);
        private.bot = Some("bot".into());
        private.group = Some(Chat::default());
        let mut group = thread(None, None);
        group.group = Some(Chat { group: Some("group".into()), ..Default::default() });
        let mut member = thread(None, None);
        member.bot = private.bot.clone();
        member.member_of = Some(group.id);
        let (bot_chat, group_chat, topic) = (private.id, group.id, member.id);
        store.threads.extend([private, group, member]);
        for workspace in [Some("workspace".into()), None] {
            store.tabs.push(TabSet {
                project: None, workspace, tabs: vec![Some(group_chat), Some(topic), Some(bot_chat)], active: 2,
            });
        }
        store.tabs.push(TabSet { project: None, workspace: None, tabs: vec![Some(group_chat)], active: 0 });
        store.close_hidden_chat_tabs();
        for set in &store.tabs[..2] {
            if cfg!(feature = "bot-groups") {
                assert_eq!(set.tabs, [Some(group_chat), Some(bot_chat)]);
            } else {
                assert_eq!(set.tabs, [Some(bot_chat)]);
            }
            assert_eq!(set.current(), Some(bot_chat));
        }
        let lone = &store.tabs[2];
        assert_eq!(lone.tabs, [cfg!(feature = "bot-groups").then_some(group_chat)]);
        assert_eq!(lone.active, 0);
        assert_eq!(store.threads.len(), 3);
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;
    use serde_json::json;

    fn ended(thread: &mut Thread, usage: Value) {
        thread.apply(AgentEvent::TurnEnded {
            turn_id: "t".into(),
            outcome: "completed".into(),
            error: None,
            usage: Some(usage),
            timing: None,
            text: None,
        });
    }

    #[test]
    fn a_claude_turn_keeps_what_it_took() {
        let mut thread = Thread::new(None, "claude".into(), "full".into());
        ended(&mut thread, json!({
            "usage": {"input_tokens": 4, "cache_creation_input_tokens": 18987,
                      "cache_read_input_tokens": 40226, "output_tokens": 283,
                      "iterations": [{"input_tokens": 2, "cache_read_input_tokens": 27673,
                                      "cache_creation_input_tokens": 3867, "output_tokens": 218}]},
            "num_turns": 2,
        }));
        let Some(ChatItem::TurnEnd { usage: Some(usage), .. }) = thread.items.last() else { panic!("no usage") };
        assert_eq!((usage.input, usage.cache_read, usage.cache_write, usage.output), (4, 40226, Some(18987), 283));
        assert_eq!(usage.requests, Some(2));
        assert_eq!(usage.context, Some(2 + 27673 + 3867 + 218));
        let rate = usage.hit_rate().unwrap();
        assert!((rate - 40226.0 / (4.0 + 40226.0 + 18987.0)).abs() < 1e-9);
    }

    fn codex(input: u64, cached: u64, output: u64) -> Value {
        json!({
            "total": {"inputTokens": input, "cachedInputTokens": cached, "outputTokens": output},
            "last": {"totalTokens": 30_000},
        })
    }

    #[test]
    fn a_codex_turn_is_what_it_added_to_the_session() {
        let mut thread = Thread::new(None, "codex".into(), "full".into());
        ended(&mut thread, codex(10_000, 2_000, 500));
        ended(&mut thread, codex(40_000, 26_000, 800));
        let usages: Vec<TurnUsage> = thread.items.iter().filter_map(|i| match i {
            ChatItem::TurnEnd { usage, .. } => *usage,
            _ => None,
        }).collect();
        assert_eq!((usages[0].input, usages[0].cache_read, usages[0].output), (8_000, 2_000, 500));
        // The second turn: 30k more input, 24k of it cached.
        assert_eq!((usages[1].input, usages[1].cache_read, usages[1].output), (6_000, 24_000, 300));
        assert_eq!(usages[1].cache_write, None);
        // A new session counts from nothing again.
        ended(&mut thread, codex(5_000, 0, 100));
        let Some(ChatItem::TurnEnd { usage: Some(last), .. }) = thread.items.last() else { panic!() };
        assert_eq!((last.input, last.output), (5_000, 100));
    }

    #[test]
    fn cumulative_usage_follows_the_native_conversation_across_handoffs_and_resets() {
        let mut thread = Thread::new(None, "codex".into(), "full".into());
        ended(&mut thread, codex(1_000, 100, 50));
        thread.switch("codex".into(), Some("another model".into()), "a".into(), "b".into());
        ended(&mut thread, codex(1_500, 200, 100));
        thread.switch("other".into(), None, "b".into(), "other".into());
        ended(&mut thread, codex(3_000, 500, 300));
        thread.switch("codex".into(), None, "other".into(), "a".into());
        ended(&mut thread, codex(4_000, 800, 400));
        thread.items.push(ChatItem::User(UserMessage { fresh: true, ..Default::default() }));
        ended(&mut thread, codex(9_000, 2_000, 650));
        ended(&mut thread, codex(10_000, 2_250, 750));
        thread.switch("other".into(), None, "a".into(), "other".into());
        ended(&mut thread, codex(4_500, 750, 400));

        let turns: Vec<_> = thread.items.iter().filter_map(|item| match item {
            ChatItem::TurnEnd { usage: Some(u), .. } => Some((u.input, u.cache_read, u.output)),
            _ => None,
        }).collect();
        assert_eq!(turns, [
            (900, 100, 50), (400, 100, 50), (2_500, 500, 300), (1_900, 600, 300),
            (7_000, 2_000, 650), (750, 250, 100), (3_750, 750, 400),
        ]);
    }

    #[test]
    fn the_turn_that_sent_everything_again_is_found() {
        let turn = |at: u64, write: u64, context: u64| ChatItem::TurnEnd {
            ms: Some(10_000),
            at: Some(at),
            usage: Some(TurnUsage {
                input: 10,
                output: 100,
                cache_read: 5_000,
                cache_write: Some(write),
                context: Some(context),
                ..Default::default()
            }),
        };
        let user = || ChatItem::User("go".into());
        let items = vec![
            user(), turn(1_000, 150_000, 150_000),
            user(), turn(1_100, 2_000, 152_000),
            // Two hours later: all of it written again.
            user(), turn(1_100 + 2 * 3600 + 10, 152_000, 153_000),
        ];
        assert_eq!(cache_miss(&items, 1), None);
        assert_eq!(cache_miss(&items, 3), None);
        assert_eq!(cache_miss(&items, 5), Some((152_000, CacheMiss::Expired { idle: 2 * 3600 })));

        // Right after a switch of model: the new one has no cache yet.
        let switched = vec![
            user(), turn(1_000, 150_000, 150_000),
            ChatItem::Handoff { from_agent: "claude".into(), from_label: "Opus".into(), to_agent: "claude".into(), to_label: "Sonnet".into() },
            user(), turn(1_200, 150_500, 151_000),
        ];
        assert_eq!(cache_miss(&switched, 4), Some((150_500, CacheMiss::Switched)));

        // A fresh task deliberately starts without the old conversation.
        // Only its next turn has a previous cache to compare against.
        let reset = vec![
            user(), turn(1_000, 150_000, 150_000),
            ChatItem::User(UserMessage { fresh: true, ..Default::default() }), turn(10_000, 151_000, 152_000),
            user(), turn(20_000, 152_000, 153_000),
        ];
        assert_eq!(cache_miss(&reset, 3), None);
        assert_eq!(cache_miss(&reset, 5), Some((152_000, CacheMiss::Expired { idle: 9_990 })));

        // A small conversation is not worth a warning.
        let small = vec![user(), turn(1_000, 5_000, 5_000), user(), turn(9_000, 5_100, 5_200)];
        assert_eq!(cache_miss(&small, 3), None);
    }

    #[test]
    fn claude_context_is_its_last_request_not_the_turns_sum() {
        // A two-request turn, as Claude Code reports it.
        let usage = json!({
            "usage": {
                "input_tokens": 4, "cache_creation_input_tokens": 18987,
                "cache_read_input_tokens": 40226, "output_tokens": 283,
                "iterations": [{"input_tokens": 2, "cache_read_input_tokens": 27673,
                                "cache_creation_input_tokens": 3867, "output_tokens": 218}],
            },
            "model_usage": {"claude-haiku-5-5": {"contextWindow": 1_000_000}},
        });
        assert_eq!(
            ContextUsage::from_turn(&usage),
            Some(ContextUsage { tokens: 2 + 27673 + 3867 + 218, window: Some(1_000_000), cache_ttl_secs: None })
        );
    }

    #[test]
    fn claude_cache_ttl_detected_from_ephemeral_fields() {
        let one_hour = json!({
            "usage": {
                "iterations": [{
                    "cache_read_input_tokens": 210_000,
                    "cache_creation": { "ephemeral_1h_input_tokens": 500 }
                }]
            }
        });
        assert_eq!(ContextUsage::from_turn(&one_hour).and_then(|c| c.cache_ttl_secs), Some(3600));

        let five_min = json!({
            "usage": {
                "iterations": [{
                    "cache_read_input_tokens": 210_000,
                    "cache_creation": { "ephemeral_5m_input_tokens": 500 }
                }]
            }
        });
        assert_eq!(ContextUsage::from_turn(&five_min).and_then(|c| c.cache_ttl_secs), Some(300));
    }

    #[test]
    fn token_counts_read_short() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(2_500), "2.5k");
        assert_eq!(format_tokens(48_700), "49k");
        assert_eq!(format_tokens(222_400), "222k");
        assert_eq!(format_tokens(1_000_000), "1M");
        assert_eq!(format_tokens(2_500_000), "2.5M");
    }

    #[test]
    fn codex_and_acp_contexts() {
        let codex = json!({"total": {"totalTokens": 900_000}, "last": {"totalTokens": 52_000}, "modelContextWindow": 272_000});
        assert_eq!(ContextUsage::from_turn(&codex), Some(ContextUsage { tokens: 52_000, window: Some(272_000), cache_ttl_secs: None }));
        let acp = json!({"sessionUpdate": "usage_update", "used": 8000, "size": 200_000});
        assert_eq!(ContextUsage::from_turn(&acp), Some(ContextUsage { tokens: 8000, window: Some(200_000), cache_ttl_secs: None }));
        assert_eq!(ContextUsage::from_turn(&json!({"usage": {"input_tokens": 5}})), None);
    }

    #[test]
    fn a_large_context_is_stale_once_the_cache_has_expired() {
        let mut thread = Thread::new(None, "claude".into(), "full".into());
        ended(&mut thread, json!({"usage": {"iterations": [{"cache_read_input_tokens": 250_000}]}}));
        let ended_at = thread.last_turn_at().unwrap();
        assert_eq!(thread.stale_large_context(ended_at + 60), None);
        assert_eq!(thread.stale_large_context(ended_at + CACHE_TTL_SECS), Some(250_000));

        // Proactive compaction window is [expires - IDLE_COMPACTION_LEAD_SECS, expires).
        let expires = ended_at + CACHE_TTL_SECS;
        assert!(!thread.idle_compaction_due(expires - IDLE_COMPACTION_LEAD_SECS - 1));
        assert!(thread.idle_compaction_due(expires - IDLE_COMPACTION_LEAD_SECS));
        assert!(thread.idle_compaction_due(expires - 1));
        assert!(!thread.idle_compaction_due(expires));

        // 5-minute API key cache TTL is respected dynamically.
        ended(&mut thread, json!({"usage": {"iterations": [{
            "cache_read_input_tokens": 250_000,
            "cache_creation": { "ephemeral_5m_input_tokens": 100 }
        }]}}));
        let ended_5m = thread.last_turn_at().unwrap();
        assert_eq!(thread.stale_large_context(ended_5m + 299), None);
        assert_eq!(thread.stale_large_context(ended_5m + 300), Some(250_000));
        assert!(thread.idle_compaction_due(ended_5m + 180));

        // Already compacted threads do not re-trigger compaction.
        thread.items.push(ChatItem::User("/compact".into()));
        assert_eq!(thread.stale_large_context(ended_5m + 400), None);
        assert!(!thread.idle_compaction_due(ended_5m + 180));
        thread.items.push(ChatItem::User("next question".into()));

        // A turn without usage keeps the last known size.
        ended(&mut thread, json!({}));
        assert_eq!(thread.context.map(|c| c.tokens), Some(250_000));

        // Below 200k tokens is not compacted.
        ended(&mut thread, json!({"usage": {"iterations": [{"cache_read_input_tokens": 150_000}]}}));
        assert_eq!(thread.stale_large_context(ended_at + 10 * CACHE_TTL_SECS), None);

        // Another agent's context is not this one's.
        ended(&mut thread, json!({"usage": {"iterations": [{"cache_read_input_tokens": 250_000}]}}));
        thread.switch("codex".into(), None, "Claude".into(), "Codex".into());
        assert_eq!(thread.context, None);
    }

    #[test]
    fn manual_unarchive_exempts_until_next_message() {
        let mut thread = Thread::new(None, "claude".into(), "full".into());
        thread.mark_settled(true, 1000);
        assert!(thread.settled);
        assert_eq!(thread.settled_at, Some(1000));
        assert!(!thread.auto_archive_exempt);

        thread.mark_settled(false, 2000);
        assert!(!thread.settled);
        assert_eq!(thread.settled_at, None);
        assert!(thread.auto_archive_exempt);

        assert!(!thread.resume_from_message());
        assert!(!thread.auto_archive_exempt);

        thread.mark_settled(true, 3000);
        assert!(thread.resume_from_message());
        assert!(!thread.settled);
        assert_eq!(thread.settled_at, None);
        assert!(!thread.auto_archive_exempt);
    }
}

#[cfg(test)]
mod other_devices_tests {
    use super::*;

    #[test]
    fn nothing_of_another_device_is_kept_here() {
        let _turn = crate::live::lock_test_feed();
        let path = std::env::temp_dir().join(format!("codey-other-devices-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let thread = |id: u64, machine: Option<&str>| {
            let mut t = Thread::new(None, "claude".into(), "full".into());
            t.id = id;
            t.machine = machine.map(str::to_string);
            t.items.push(ChatItem::Assistant("hi".into()));
            t
        };
        let (mine, theirs, server) = (thread(1, None), thread(2, Some("dev_mini")), thread(3, Some("ssh:box")));
        let workspace = |device: Option<&str>| Workspace::new("w".into(), None, device.map(str::to_string), None);

        // A former version kept another device's thread and workspace.
        let db = Db::open(&path).unwrap();
        db.save_threads(&[mine.clone(), theirs.clone(), server.clone()]).unwrap();
        db.set_setting("workspaces", &vec![workspace(None), workspace(Some("dev_mini")), workspace(Some("ssh:box"))]);
        drop(db);

        // Opened again: they are not shown, and the next save drops them.
        let db = Db::open(&path).unwrap();
        let mut store = Store { threads: db.load_threads(), workspaces: db.setting("workspaces").unwrap(), db: Some(db), ..Default::default() };
        store.drop_other_devices();
        let ids: Vec<u64> = store.threads.iter().map(|t| t.id).collect();
        assert!(ids.contains(&mine.id) && ids.contains(&server.id) && !ids.contains(&theirs.id));
        assert_eq!(store.workspaces.len(), 2);

        // Shown again while it is connected: still never saved.
        store.threads.push(theirs.clone());
        store.workspaces.push(workspace(Some("dev_mini")));
        store.save();
        let db = Db::open(&path).unwrap();
        let saved: Vec<u64> = db.load_threads().iter().map(|t| t.id).collect();
        assert!(saved.contains(&mine.id) && saved.contains(&server.id) && !saved.contains(&theirs.id));
        let workspaces: Vec<Workspace> = db.setting("workspaces").unwrap();
        assert!(workspaces.iter().all(|w| w.device.as_deref() != Some("dev_mini")));
        assert_eq!(workspaces.len(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn empty_ordinary_threads_are_not_persisted_and_are_dropped_on_load() {
        let _turn = crate::live::lock_test_feed();
        let path = std::env::temp_dir().join(format!("codey-empty-threads-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let mut real = Thread::new(None, "claude".into(), "full".into());
        real.id = 101;
        real.items.push(ChatItem::User("hello".into()));

        let mut ghost = Thread::new(None, "antigravity".into(), "full".into());
        ghost.id = 102;
        ghost.title = "failed first turn".into();

        let mut bot_chat = Thread::new(None, "claude".into(), "full".into());
        bot_chat.id = 103;
        bot_chat.bot = Some("bot_1".into());
        bot_chat.group = Some(crate::bots::Chat::default());

        // Legacy DB already has an empty ordinary thread row.
        let db = Db::open(&path).unwrap();
        db.save_threads(&[real.clone(), ghost.clone(), bot_chat.clone()]).unwrap();
        drop(db);

        let db = Db::open(&path).unwrap();
        let mut store = Store { threads: db.load_threads(), db: Some(db), ..Default::default() };
        assert!(store.drop_empty_threads());
        assert!(!store.drop_empty_threads());
        let ids: Vec<u64> = store.threads.iter().map(|t| t.id).collect();
        assert!(ids.contains(&real.id) && ids.contains(&bot_chat.id) && !ids.contains(&ghost.id));

        // Even if an empty ordinary thread is in memory (e.g. pending first turn),
        // Store::save() does not write it to SQLite.
        store.threads.push(ghost.clone());
        store.save();
        let db = Db::open(&path).unwrap();
        let saved: Vec<u64> = db.load_threads().iter().map(|t| t.id).collect();
        assert!(saved.contains(&real.id) && saved.contains(&bot_chat.id) && !saved.contains(&ghost.id));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn remote_bots_map_to_their_devices_workspaces_and_stay_off_disk() {
        let _turn = crate::live::lock_test_feed();
        let path = std::env::temp_dir().join(format!("codey-remote-bots-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let local_ws = Workspace::new("Here".into(), None, None, None);
        let remote_ws_1 = Workspace::new("Mini 1".into(), None, Some("dev_mini".into()), Some("Mini".into()));
        let remote_ws_2 = Workspace::new("Mini 2".into(), None, Some("dev_mini".into()), Some("Mini".into()));

        let local_bot = crate::bots::Bot::new("Local".into(), "🤖".into(), "claude".into(), "edit".into());
        let mut remote_bot = crate::bots::Bot::new("Remote".into(), "🦊".into(), "codex".into(), "edit".into());
        remote_bot.device = Some("dev_mini".into());
        remote_bot.workspace = Some(remote_ws_2.id.clone());
        let mut remote_bot_default = crate::bots::Bot::new("Fallback".into(), "🦉".into(), "codex".into(), "edit".into());
        remote_bot_default.device = Some("dev_mini".into());

        let db = Db::open(&path).unwrap();
        let store = Store {
            workspaces: vec![local_ws.clone(), remote_ws_1.clone(), remote_ws_2.clone()],
            bots: vec![local_bot.clone(), remote_bot.clone(), remote_bot_default.clone()],
            db: Some(db),
            ..Default::default()
        };

        // Each bot resolves only within its own device's workspaces.
        assert_eq!(store.bot_workspace(&local_bot).map(|w| w.id.as_str()), Some(local_ws.id.as_str()));
        assert_eq!(store.bot_workspace(&remote_bot).map(|w| w.id.as_str()), Some(remote_ws_2.id.as_str()));
        assert_eq!(store.bot_workspace(&remote_bot_default).map(|w| w.id.as_str()), Some(remote_ws_1.id.as_str()));

        // Saving persists only this device's bots, never mirrored remote ones.
        store.save();
        let db = Db::open(&path).unwrap();
        let saved_bots: Vec<crate::bots::Bot> = db.setting("bots").unwrap_or_default();
        assert_eq!(saved_bots.len(), 1);
        assert_eq!(saved_bots[0].id, local_bot.id);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn isolation_migration_clears_only_local_isolated_native_ids_and_seen() {
        let mut local = Thread::new(None, "codex".into(), "edit".into());
        local.native_ids.insert("codex".into(), "old-codex-thread".into());
        local.native_ids.insert("gemini".into(), "keep-gemini".into());
        local.seen.insert("codex".into(), 4);
        local.seen.insert("gemini".into(), 4);

        let mut remote = Thread::new(None, "codex".into(), "edit".into());
        remote.machine = Some("dev_mini".into());
        remote.native_ids.insert("codex".into(), "remote-codex".into());
        remote.seen.insert("codex".into(), 2);

        let mut threads = vec![local, remote];
        let changed = clear_legacy_isolated_native_ids(&mut threads, |agent| agent == "codex");
        assert!(changed);
        assert!(!threads[0].native_ids.contains_key("codex"));
        assert!(!threads[0].seen.contains_key("codex"));
        assert_eq!(threads[0].native_ids.get("gemini").map(String::as_str), Some("keep-gemini"));
        assert_eq!(threads[0].seen.get("gemini"), Some(&4));
        // Remote threads stay untouched on this device.
        assert_eq!(threads[1].native_ids.get("codex").map(String::as_str), Some("remote-codex"));
        assert_eq!(threads[1].seen.get("codex"), Some(&2));
        // Running again is a no-op.
        assert!(!clear_legacy_isolated_native_ids(&mut threads, |agent| agent == "codex"));
    }
}
