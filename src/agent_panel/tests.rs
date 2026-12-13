//! Unit tests for agent_panel turn grouping, links, and composer layout.

use super::*;

#[cfg(test)]
mod group_tests {
    use super::{Block, fit_image_dimensions, group_items, split_turns, summarize_group, tool_line, worked_for};
    use crate::threads::{ChatItem, ToolStatus};

    #[test]
    fn fit_image_dimensions_preserves_aspect_ratio_without_upscaling() {
        // Wide banner fits max_w with matching slim height (no vertical padding).
        assert_eq!(fit_image_dimensions((1600, 180), 360., 260.), (360., 41.));
        // Tall portrait fits max_h with matching slim width.
        assert_eq!(fit_image_dimensions((600, 1200), 360., 260.), (130., 260.));
        // Standard 4:3 fits within both bounds.
        assert_eq!(fit_image_dimensions((1200, 900), 360., 260.), (347., 260.));
        // Small images are never upscaled.
        assert_eq!(fit_image_dimensions((80, 60), 360., 260.), (80., 60.));
    }

    #[test]
    fn private_chat_resolves_a_runnable_agent_before_its_first_send() {
        use super::{AgentInfo, Thread, needs_private_agent_choice, private_chat_selection};
        let agent = |id: &str, available: bool| -> AgentInfo {
            serde_json::from_value(serde_json::json!({"id":id,"available":available})).unwrap()
        };
        let detected = [agent("claude", false), agent("codex", true), agent("gemini", true)];
        let enabled = ["claude", "codex", "gemini"].map(String::from);
        let mut chat = Thread::new(None, "claude".into(), "ask".into());
        chat.bot = Some("reviewer".into());
        chat.model = Some("opus".into());
        chat.effort = Some("high".into());
        assert_eq!(private_chat_selection(&chat, None, &enabled, None), (None, None, None));
        assert_eq!(private_chat_selection(&chat, Some(&detected[..1]), &enabled, None), (None, None, None));
        assert_eq!(private_chat_selection(&chat, Some(&detected), &[], None), (None, None, None));
        let offered = private_chat_selection(&chat, Some(&detected), &enabled, Some("gemini"));
        assert_eq!(offered, (Some("gemini".into()), None, None));
        assert!(needs_private_agent_choice(&chat, offered.0.as_deref()));
        chat.agent.clear();
        assert!(!needs_private_agent_choice(&chat, Some("codex")));
        assert_eq!(private_chat_selection(&chat, Some(&detected), &enabled, None), (Some("codex".into()), None, None));
        chat.agent = "codex".into();
        chat.model = Some("chosen".into());
        let selected = private_chat_selection(&chat, Some(&detected), &[], Some("gemini"));
        assert_eq!(selected, (Some("codex".into()), Some("chosen".into()), Some("high".into())));
        assert!(!needs_private_agent_choice(&chat, selected.0.as_deref()));
    }

    #[test]
    fn private_chat_tab_keeps_the_bot_identity_while_its_topic_runs() {
        use super::{ChatTab, ChatTabIcon, Shared};
        use crate::bots::{Bot, Chat};
        use crate::threads::{Store, Thread};

        let bot = Bot::new("Reviewer".into(), "🦉".into(), "claude".into(), "ask".into());
        let mut chat = Thread::new(None, "claude".into(), "ask".into());
        let mut topic = Thread::new(None, "codex".into(), "ask".into());
        let (chat_id, topic_id) = (chat.id, topic.id);
        chat.bot = Some(bot.id.clone());
        chat.title = "Old bot name".into();
        chat.group = Some(Chat {
            bots: vec![bot.id.clone()],
            members: [(bot.id.clone(), topic_id)].into(),
            ..Default::default()
        });
        topic.bot = Some(bot.id.clone());
        topic.member_of = Some(chat_id);
        topic.title = "Investigate the timeout".into();
        let bot_id = bot.id.clone();
        let mut state = Shared::new(Store::default());
        state.store.bots.push(bot);
        state.store.threads.extend([chat, topic]);

        for running in [false, true] {
            if running {
                state.running.insert(topic_id);
            }
            let tab = ChatTab::from_thread(Some(chat_id), &state);
            assert_eq!(tab.title, "Reviewer");
            assert_eq!(tab.running, running);
            assert!(matches!(tab.icon, ChatTabIcon::Bot { id, avatar } if id == bot_id && avatar == "🦉"));
        }

        let tab = ChatTab::from_thread(Some(topic_id), &state);
        assert_eq!(tab.title, "Investigate the timeout");
        assert!(matches!(tab.icon, ChatTabIcon::Agent(agent) if agent == "codex"));
    }

    #[test]
    fn group_chat_tab_keeps_the_group_identity_while_a_member_runs() {
        use super::{ChatTab, ChatTabIcon, Shared};
        use crate::bots::{Chat, Group};
        use crate::threads::{Store, Thread};

        let bot = "reviewer".to_string();
        let group = Group::new("Review team".into(), vec![bot.clone()], None);
        let mut chat = Thread::new(None, String::new(), "ask".into());
        let mut member = Thread::new(None, "codex".into(), "ask".into());
        let chat_id = chat.id;
        let member_id = member.id;
        chat.title = "Old group name".into();
        chat.group = Some(Chat {
            group: Some(group.id.clone()),
            bots: group.bots.clone(),
            members: [(bot.clone(), member_id)].into(),
            ..Default::default()
        });
        member.bot = Some(bot);
        member.member_of = Some(chat_id);
        let mut state = Shared::new(Store::default());
        state.store.groups.push(group);
        state.store.threads.extend([chat, member]);

        let tab = ChatTab::from_thread(Some(chat_id), &state);
        assert_eq!(tab.title, "Review team");
        assert!(!tab.running);

        state.store.groups[0].name = "Design review".into();
        state.running.insert(member_id);
        let tab = ChatTab::from_thread(Some(chat_id), &state);
        assert_eq!(tab.title, "Design review");
        assert!(tab.running);
        assert!(matches!(tab.icon, ChatTabIcon::Group(id) if id == chat_id));
    }

    #[test]
    fn message_bold_before_chinese_prose() {
        use crate::style::normalize_markdown_bold;

        let source = "- **已暂停：**每天检查\n- **周一 09:00 可能有两个任务：**10 月 26 日创建";
        let expected = "- **已暂停：** 每天检查\n- **周一 09:00 可能有两个任务：** 10 月 26 日创建";
        assert_eq!(normalize_markdown_bold(source), expected);
        for source in [
            "`**已暂停：**每天`",
            "```text\n**已暂停：**每天\n```",
            r"\**已暂停：**每天",
            "**已暂停：** 每天",
        ] {
            assert_eq!(normalize_markdown_bold(source), source);
        }
    }

    fn tool(title: &str, status: ToolStatus) -> ChatItem {
        ChatItem::Tool {
            id: "c".into(),
            title: title.into(),
            detail: None,
            path: None,
            output: None,
            status,
            code: None,
            images: Vec::new(),
        }
    }

    fn allowed() -> ChatItem {
        ChatItem::Approval {
            request_id: "r".into(),
            title: "Allow Computer Use to use \"Music\"?".into(),
            detail: None,
            options: Vec::new(),
            decision: Some("allow_session".into()),
        }
    }

    #[test]
    fn approvals_disappear_and_tool_runs_fold() {
        let items = vec![
            ChatItem::User("play".into()),
            allowed(),
            tool("Computer", ToolStatus::Done),
            allowed(),
            tool("Run", ToolStatus::Failed),
            ChatItem::Assistant("done".into()),
            allowed(),
            tool("Run", ToolStatus::Done),
        ];
        let all: Vec<usize> = (0..items.len()).collect();
        let blocks = group_items(&items, &all);
        assert_eq!(blocks[0], Block::Single(0));
        let Block::Group(ixs) = &blocks[1] else { panic!("tools should fold") };
        assert_eq!(ixs, &vec![1, 2, 3, 4]);
        assert_eq!(blocks[2], Block::Single(5));
        // A lone tool stays a single line and its approval is dropped.
        assert_eq!(blocks[3], Block::Single(7));
        assert_eq!(blocks.len(), 4);

        let (summary, failed, _) = summarize_group(&items, ixs);
        assert_eq!(summary, "Used the computer, ran 1 command");
        // A command exiting non-zero is not counted as a failure.
        assert_eq!(failed, 0);
    }

    #[test]
    fn multiline_tool_titles_stay_on_one_line() {
        let title = "Run python -c\nprint('hello')\nprint('world')";
        let (_, label) = tool_line(title, None, false, None);
        assert_eq!(label, "Run python -c");
        let items = [tool(title, ToolStatus::Done), tool("Read", ToolStatus::Done)];
        assert_eq!(summarize_group(&items, &[0, 1]).0, "Run python -c, read 1 file");
    }

    #[test]
    fn finished_turns_fold_their_work_and_keep_the_answer() {
        let items = vec![
            ChatItem::User("q".into()),
            ChatItem::Assistant("I'll look.".into()),
            tool("Read", ToolStatus::Done),
            tool("Run", ToolStatus::Done),
            ChatItem::Assistant("Answer".into()),
            ChatItem::TurnEnd { ms: Some(381_000), at: None, usage: None },
            ChatItem::User("next".into()),
            ChatItem::Assistant("Working on it".into()),
        ];
        let turns = split_turns(&items);
        assert_eq!(turns.len(), 2);
        assert_eq!((turns[0].user, &turns[0].work, &turns[0].visible), (Some(0), &vec![1, 2, 3, 5], &vec![4]));
        assert_eq!(turns[0].end, Some(5));
        assert_eq!(turns[0].copyable_answer(&items), Some((4, "Answer".into())));
        assert_eq!(worked_for(turns[0].ms), "Worked for 6m 21s");
        assert_eq!(turns[1].end, None);
    }

    #[test]
    fn control_lines_accept_streamed_prefixes_and_filter_each_marker_once() {
        use super::without_control_lines;
        for fragment in ["<remember", "a <remember-example> tag"] {
            assert_eq!(without_control_lines(fragment), fragment);
        }
        assert_eq!(without_control_lines("answer\n<remember>part of a note"), "answer");
        assert_eq!(
            without_control_lines("answer\n[MODE_UPDATE] yolo\n<remember scope=\"me\">private</remember>\n<new-topic/>"),
            "answer",
        );
    }

    #[test]
    fn member_work_uses_absolute_indices_and_keeps_the_public_reply_separate() {
        let mut approval = allowed();
        if let ChatItem::Approval { decision, .. } = &mut approval { *decision = None; }
        let mut image = tool("Generate image", ToolStatus::Done);
        if let ChatItem::Tool { images, .. } = &mut image { images.push("picture.png".into()); }
        let items = [
            tool("Read", ToolStatus::Done),
            ChatItem::User("chat prompt with history".into()),
            ChatItem::Thinking("thinking".into()),
            ChatItem::Assistant("<remember>private</remember>".into()),
            tool("Run", ToolStatus::Done),
            approval,
            image,
            ChatItem::Assistant("published separately".into()),
            ChatItem::Error("reported by the chat".into()),
            ChatItem::TurnEnd { ms: Some(42), at: None, usage: None },
            tool("Read", ToolStatus::Done),
        ];
        let turn = super::Turn::member_work(&items, 1..10).unwrap();
        assert_eq!(turn.work, [2, 4, 9]);
        assert_eq!(turn.visible, [5, 6]);
        assert_eq!((turn.user, turn.end, turn.ms), (None, Some(9), Some(42)));
        assert!(turn.copyable_answer(&items).is_none());
        assert!(super::Turn::member_work(&items, 7..10).is_none());
        assert!(super::Turn::member_work(&[allowed()], 0..usize::MAX).is_none());
    }

    #[test]
    fn finished_turns_keep_usage_without_a_copyable_answer() {
        let usage = crate::threads::TurnUsage { output: 11, ..Default::default() };
        for item in [
            tool("Run", ToolStatus::Done),
            ChatItem::Error("failed".into()),
            ChatItem::Assistant("[MODE_UPDATE] yolo".into()),
        ] {
            let items = [ChatItem::User("go".into()), item, ChatItem::TurnEnd { ms: None, at: None, usage: Some(usage) }];
            let turns = split_turns(&items);
            let end = turns[0].end.expect("a finished turn has a footer");
            assert!(matches!(items[end], ChatItem::TurnEnd { usage: Some(u), .. } if u == usage));
            assert_eq!(turns[0].copyable_answer(&items), None);
        }
    }

    #[test]
    fn tool_lines_read_like_sentences() {
        let root = std::path::Path::new("/p");
        assert_eq!(tool_line("Run", Some("cargo test\nmore"), false, None).1, "Ran cargo test");
        assert_eq!(tool_line("Read", Some("/p/src/main.rs"), false, Some(root)).1, "Read src/main.rs");
        assert_eq!(tool_line("Web", Some("\"RouteAny\" router"), false, None).1, "Searched the web for \"RouteAny\" router");
        assert_eq!(tool_line("Computer", Some("Play the song"), false, None).1, "Play the song");
    }

    #[test]
    fn legacy_acp_tools_summarize_and_format_like_codex() {
        let items = vec![
            tool("File ../../.codey/images/paste-a.png", ToolStatus::Done),
            tool("File ../../.codey/images/paste-b.png", ToolStatus::Done),
            tool("rg -n \"secondary\" src/style.rs", ToolStatus::Failed),
            tool("File src/agent_panel.rs", ToolStatus::Done),
            tool("File src/themes.rs", ToolStatus::Done),
        ];
        assert_eq!(
            tool_line("File ../../.codey/images/paste-a.png", None, false, None).1,
            "Viewed paste-a.png",
        );
        assert_eq!(
            tool_line("rg -n \"secondary\" src/style.rs", None, false, None).1,
            "Ran rg -n \"secondary\" src/style.rs",
        );
        assert_eq!(
            tool_line("File src/agent_panel.rs", None, false, None).1,
            "Read src/agent_panel.rs",
        );
        let (summary, failed, _) = summarize_group(&items, &[0, 1, 2, 3, 4]);
        assert_eq!(summary, "Viewed 2 images, ran 1 command, read 2 files");
        assert_eq!(failed, 0);
    }

    #[test]
    fn thinking_separates_tool_batches_and_updates_live_status() {
        use super::{live_turn_status, thinking_preview};

        let items = vec![
            ChatItem::User("check theme".into()),
            tool("Read", ToolStatus::Done),
            tool("Read", ToolStatus::Done),
            ChatItem::Thinking("\n**Checking button background**\nInspecting secondary tokens".into()),
            ChatItem::Tool {
                id: "c3".into(),
                title: "Run".into(),
                detail: Some("rg -n secondary src/style.rs".into()),
                path: None,
                output: None,
                status: ToolStatus::Running,
                code: None,
                images: Vec::new(),
            },
        ];
        let body: Vec<usize> = (1..items.len()).collect();
        let blocks = group_items(&items, &body);
        assert_eq!(blocks, vec![Block::Group(vec![1, 2]), Block::Single(3), Block::Single(4)]);

        assert_eq!(
            thinking_preview("\n**Checking button background**\nInspecting secondary tokens", true),
            "Checking button background",
        );
        assert_eq!(
            thinking_preview("\nFirst line\nSecond line", false),
            "First line",
        );
        assert_eq!(
            thinking_preview("\nFirst line\nSecond line", true),
            "Second line",
        );

        let turns = split_turns(&items);
        assert_eq!(
            live_turn_status(&items, turns.last(), None),
            "Running rg -n secondary src/style.rs",
        );

        // After the tool finishes, status transitions to analyzing results.
        let mut done_items = items.clone();
        if let ChatItem::Tool { status, .. } = &mut done_items[4] {
            *status = ToolStatus::Done;
        }
        let done_turns = split_turns(&done_items);
        assert_eq!(
            live_turn_status(&done_items, done_turns.last(), None),
            "Analyzing results…",
        );

        // When Thinking is newest, status shows the heading.
        let thinking_items = items[..4].to_vec();
        let thinking_turns = split_turns(&thinking_items);
        assert_eq!(
            live_turn_status(&thinking_items, thinking_turns.last(), None),
            "Thought · Checking button background",
        );
    }

    #[test]
    fn bot_composer_expands_and_collapses_without_oscillating() {
        use super::next_bot_composer_expanded;

        // Empty or short single-line input stays in the pill.
        assert!(!next_bot_composer_expanded(false, "", false, 1, true));
        assert!(!next_bot_composer_expanded(false, "hello", false, 1, true));

        // Explicit newline, soft-wrap, or attachments expand into the card.
        assert!(next_bot_composer_expanded(false, "hello\nworld", false, 2, false));
        assert!(next_bot_composer_expanded(false, "long line", false, 2, false));
        assert!(next_bot_composer_expanded(false, "", true, 1, true));

        // Once expanded, widening the textarea can reduce wrap_rows back to 1;
        // stay expanded until the text fits comfortably within single-line width.
        assert!(next_bot_composer_expanded(true, "long line", false, 1, false));
        assert!(!next_bot_composer_expanded(true, "short", false, 1, true));

        // Clearing text always collapses back to the pill when no files remain.
        assert!(!next_bot_composer_expanded(true, "", false, 1, false));
    }

    #[test]
    fn external_drop_accepts_only_files() {
        use super::{can_drop_composer_attachment, droppable_attachment_paths};
        use gpui_kit::ExternalPaths;

        let dir = std::env::temp_dir().join(format!("codey-drop-test-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("folder");
        std::fs::create_dir_all(&nested).unwrap();
        let file_a = dir.join("notes.txt");
        let file_b = dir.join("shot.png");
        let missing = dir.join("missing.txt");
        std::fs::write(&file_a, b"hi").unwrap();
        std::fs::write(&file_b, b"png").unwrap();

        assert_eq!(
            droppable_attachment_paths(&[nested.clone(), file_a.clone(), missing.clone(), file_b.clone()]),
            vec![file_a.clone(), file_b.clone()],
        );
        assert!(droppable_attachment_paths(&[nested.clone(), missing.clone()]).is_empty());

        let only_dir = ExternalPaths(smallvec::smallvec![nested.clone()]);
        assert!(!can_drop_composer_attachment(&only_dir));

        let mixed = ExternalPaths(smallvec::smallvec![nested, file_a]);
        assert!(can_drop_composer_attachment(&mixed));

        let unrelated = "not a file";
        assert!(!can_drop_composer_attachment(&unrelated));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generation_scope_only_surfaces_files_and_images_created_in_this_turn() {
        use super::{TurnGenerationScope, extract_generated_links, generated_tool_images};

        let dir = std::env::temp_dir().join(format!("codey-gen-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let doc = dir.join("说明.md");
        std::fs::write(&doc, "# 说明\n").unwrap();
        let img = dir.join("chart.png");
        image::RgbImage::new(4, 3).save(&img).unwrap();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        // 1. Read-only tools (Read, View image, ls, open -R) do NOT qualify as mutating.
        let readonly_items = vec![
            ChatItem::Tool {
                id: "1".into(),
                title: "Read".into(),
                detail: Some("说明.md".into()),
                path: Some(doc.clone()),
                output: None,
                status: ToolStatus::Done,
                code: None,
                images: Vec::new(),
            },
            ChatItem::Tool {
                id: "2".into(),
                title: "View image".into(),
                detail: Some("chart.png".into()),
                path: Some(img.clone()),
                output: None,
                status: ToolStatus::Done,
                code: None,
                images: vec![img.clone()],
            },
            ChatItem::Tool {
                id: "3".into(),
                title: "Run".into(),
                detail: Some("open -R 说明.md".into()),
                path: None,
                output: None,
                status: ToolStatus::Done,
                code: None,
                images: Vec::new(),
            },
        ];
        assert!(generated_tool_images(&readonly_items[1]).is_empty());
        let ro_scope = TurnGenerationScope::from_slice(&readonly_items, Some(now), Some(2000), false);
        assert!(!ro_scope.has_mutating_tool);
        let (mut imgs, mut files) = (Vec::new(), Vec::new());
        extract_generated_links(
            "[说明.md](说明.md) ![chart](chart.png)",
            Some(&dir),
            ro_scope,
            &mut imgs,
            &mut files,
        );
        assert!(imgs.is_empty());
        assert!(files.is_empty());

        // 2. A mutating Run tool inside the turn window surfaces freshly created files & images.
        let mutating_items = vec![ChatItem::Tool {
            id: "4".into(),
            title: "Run".into(),
            detail: Some("python make_report.py".into()),
            path: None,
            output: None,
            status: ToolStatus::Done,
            code: None,
            images: Vec::new(),
        }];
        let gen_scope = TurnGenerationScope::from_slice(&mutating_items, Some(now), Some(5000), false);
        assert!(gen_scope.has_mutating_tool);
        extract_generated_links(
            "[说明.md](说明.md) ![chart](chart.png)",
            Some(&dir),
            gen_scope,
            &mut imgs,
            &mut files,
        );
        assert_eq!(imgs, vec![img]);
        assert_eq!(files, vec![doc.clone()]);

        // 3. Even with a mutating tool, files whose mtime is outside the turn window are ignored.
        let old_scope = TurnGenerationScope::from_slice(&mutating_items, Some(now.saturating_sub(3600)), Some(5000), false);
        let (mut old_imgs, mut old_files) = (Vec::new(), Vec::new());
        extract_generated_links(
            "[说明.md](说明.md) ![chart](chart.png)",
            Some(&dir),
            old_scope,
            &mut old_imgs,
            &mut old_files,
        );
        assert!(old_imgs.is_empty());
        assert!(old_files.is_empty());

        // 4. Remote candidate extraction & mtime line parsing.
        let mut remote_candidates = Vec::new();
        super::extract_remote_link_candidates(
            "Generated [report.md](docs/report.md), [line](src/a.rs:10), and ![plot](plot.png)",
            Some(std::path::Path::new("/remote/ws")),
            &mut remote_candidates,
        );
        assert_eq!(
            remote_candidates,
            vec![
                std::path::PathBuf::from("/remote/ws/docs/report.md"),
                std::path::PathBuf::from("/remote/ws/plot.png"),
            ]
        );
        assert_eq!(
            super::parse_mtime_lines("1700000123\n\nnot-a-num\n", 4),
            vec![Some(1700000123), None, None, None]
        );

        // 5. Code files (.rs, .ts, .py) are excluded from written-file cards and link extraction.
        let code_file = dir.join("computer.rs");
        std::fs::write(&code_file, "fn main() {}\n").unwrap();
        let edit_code = ChatItem::Tool {
            id: "5".into(),
            title: "Edit".into(),
            detail: Some("computer.rs".into()),
            path: Some(code_file.clone()),
            output: None,
            status: ToolStatus::Done,
            code: None,
            images: Vec::new(),
        };
        let edit_doc = ChatItem::Tool {
            id: "6".into(),
            title: "Write".into(),
            detail: Some("说明.md".into()),
            path: Some(doc.clone()),
            output: None,
            status: ToolStatus::Done,
            code: None,
            images: Vec::new(),
        };
        let mut written = Vec::new();
        super::collect_written_file_from_item(&edit_code, Some(&dir), false, &mut written);
        super::collect_written_file_from_item(&edit_doc, Some(&dir), false, &mut written);
        assert_eq!(written, vec![doc.clone()]);

        let (mut code_imgs, mut code_files) = (Vec::new(), Vec::new());
        extract_generated_links(
            "Updated [computer.rs](computer.rs) and [说明.md](说明.md)",
            Some(&dir),
            gen_scope,
            &mut code_imgs,
            &mut code_files,
        );
        assert!(code_imgs.is_empty());
        assert_eq!(code_files, vec![doc.clone()]);

        let mut remote_code = Vec::new();
        super::extract_remote_link_candidates(
            "Changed [daemon.rs](src/daemon.rs) and [deck.ppt](out/deck.ppt)",
            Some(std::path::Path::new("/remote/ws")),
            &mut remote_code,
        );
        assert_eq!(remote_code, vec![std::path::PathBuf::from("/remote/ws/out/deck.ppt")]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_file_summary_computes_common_directory_and_subtitle() {
        use super::{common_parent_dir, directory_card_subtitle};
        use std::path::{Path, PathBuf};

        let ws = Path::new("/Users/dev/project");
        let same_dir = vec![
            PathBuf::from("/Users/dev/project/docs/a.md"),
            PathBuf::from("/Users/dev/project/docs/b.html"),
            PathBuf::from("/Users/dev/project/docs/c.pdf"),
        ];
        let common = common_parent_dir(&same_dir, Some(ws));
        assert_eq!(common, PathBuf::from("/Users/dev/project/docs"));
        assert_eq!(directory_card_subtitle(&common, Some(ws), true), "docs");

        let nested = vec![
            PathBuf::from("/Users/dev/project/out/slides/a.pptx"),
            PathBuf::from("/Users/dev/project/out/reports/b.html"),
            PathBuf::from("/Users/dev/project/out/c.md"),
        ];
        let common_nested = common_parent_dir(&nested, Some(ws));
        assert_eq!(common_nested, PathBuf::from("/Users/dev/project/out"));
        assert_eq!(directory_card_subtitle(&common_nested, Some(ws), true), "out");

        let root_spread = vec![
            PathBuf::from("/Users/dev/project/a.md"),
            PathBuf::from("/Users/dev/project/docs/b.md"),
            PathBuf::from("/Users/dev/project/slides/c.pptx"),
        ];
        let common_root = common_parent_dir(&root_spread, Some(ws));
        assert_eq!(common_root, PathBuf::from("/Users/dev/project"));
        assert_eq!(directory_card_subtitle(&common_root, Some(ws), true), "project");

        // Disjoint roots fall back to workspace instead of filesystem root "/".
        let disjoint = vec![
            PathBuf::from("/tmp/a.md"),
            PathBuf::from("/var/b.html"),
            PathBuf::from("/opt/c.pdf"),
        ];
        assert_eq!(common_parent_dir(&disjoint, Some(ws)), PathBuf::from("/Users/dev/project"));
    }
}

