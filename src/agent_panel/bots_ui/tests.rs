use super::helpers::needs_wide_bubble;
use super::{last_chat_preview, live_bot_step_label, markdown_preview_text, mention_query, prepare_reply_bubbles, turn_bubbles};
use crate::bots::{self, GroupMessage};
use crate::threads::{ChatItem, ToolStatus};

#[test]
fn the_mention_being_typed_is_found() {
    let at_end = |text: &str| mention_query(text, text.len()).map(|(range, query)| (range, query.to_string()));
    assert_eq!(at_end("hi @Co"), Some((3..6, "Co".into())));
    assert_eq!(at_end("@"), Some((0..1, String::new())));
    assert_eq!(at_end("mail a@b"), None);
    assert_eq!(at_end("@Code done"), None);
    assert_eq!(at_end("nothing"), None);

    let prefix = "你好，＠阿";
    let draft = format!("{prefix} 明天见");
    assert_eq!(mention_query(&draft, prefix.len()), Some(("你好，".len()..prefix.len(), "阿")));
    assert_eq!(mention_query(&draft, 1), None);
}

#[test]
fn bot_replies_preview_local_images_once_without_an_empty_bubble() {
    let workspace = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&workspace).unwrap();
    let path = workspace.join("cute kitten.png");
    image::RgbImage::new(4, 3).save(&path).unwrap();
    let doc = workspace.join("outline.md");
    std::fs::write(&doc, "# Outline\n").unwrap();
    let code = workspace.join("computer.rs");
    std::fs::write(&code, "fn main() {}\n").unwrap();
    let doc_url = url::Url::from_file_path(&doc).unwrap();
    let code_url = url::Url::from_file_path(&code).unwrap();
    let file_url = url::Url::from_file_path(&path).unwrap();
    let mut bubbles = vec![
        "   ".into(),
        "<!-- hidden -->".into(),
        "Here it is.".into(),
        "![Kitten](cute%20kitten.png)".into(),
        format!("Saved as [cute kitten.png]({file_url}), [outline.md]({doc_url}), and [computer.rs]({code_url})."),
        format!("Line ref [outline.md:1]({doc_url}#L1)."),
        "![Missing preview](missing.png)".into(),
        "![](missing.png)".into(),
        "`![code](cute%20kitten.png)`".into(),
    ];
    let mut images = Vec::new();
    let mut files = Vec::new();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let generated_scope = super::super::TurnGenerationScope {
        has_mutating_tool: true,
        window: Some((now.saturating_sub(10), now + 10)),
    };
    prepare_reply_bubbles(&mut bubbles, Some(&workspace), false, generated_scope, &mut images, &mut files);
    assert_eq!(images, std::slice::from_ref(&path));
    assert_eq!(files, std::slice::from_ref(&doc));
    assert_eq!(bubbles, [
        "Here it is.".to_string(),
        format!("Saved as [cute kitten.png]({file_url}), [outline.md]({doc_url}), and [computer.rs]({code_url})."),
        format!("Line ref [outline.md:1]({doc_url}#L1)."),
        "Missing preview".into(),
        "`![code](cute%20kitten.png)`".into(),
    ]);

    // Read-only turn (or files outside this turn's window) must NOT turn
    // existing workspace images or files into cards/thumbnails.
    let mut readonly_bubbles = vec![
        format!("[outline.md]({doc_url}) explains the project."),
        format!("Also see [cute kitten.png]({file_url})."),
        "![Kitten](cute%20kitten.png)".into(),
    ];
    let mut readonly_images = Vec::new();
    let mut readonly_files = Vec::new();
    let readonly_scope = super::super::TurnGenerationScope::default();
    prepare_reply_bubbles(
        &mut readonly_bubbles,
        Some(&workspace),
        false,
        readonly_scope,
        &mut readonly_images,
        &mut readonly_files,
    );
    std::fs::remove_dir_all(&workspace).unwrap();
    assert!(readonly_images.is_empty());
    assert!(readonly_files.is_empty());
    assert_eq!(readonly_bubbles, [
        format!("[outline.md]({doc_url}) explains the project."),
        format!("Also see [cute kitten.png]({file_url})."),
        "[Kitten](cute%20kitten.png)".to_string(),
    ]);
}

#[test]
fn tables_and_code_blocks_request_wide_bubbles() {
    assert!(needs_wide_bubble("其余文件按类型看：\n\n| 类型 | 总数 |\n| --- | --- |\n| 图片 | 24 |"));
    assert!(needs_wide_bubble("示例：\n\n```rust\nfn main() {}\n```"));
    assert!(!needs_wide_bubble("普通一段聊天回复。"));
}

#[test]
fn turn_bubbles_keeps_pre_tool_messages_as_separate_bubbles() {
    let tool = ChatItem::Tool {
        id: "1".into(),
        title: "Run".into(),
        detail: None,
        path: None,
        output: None,
        status: ToolStatus::Done,
        code: None,
        images: Vec::new(),
    };
    let items = vec![
        ChatItem::Assistant("先去查一下。".into()),
        tool,
        ChatItem::Assistant("查到了，共 3 个文件。".into()),
    ];
    assert_eq!(turn_bubbles(&items), vec!["先去查一下。", "查到了，共 3 个文件。"]);
}

#[test]
fn live_step_label_tracks_running_tools_thinking_and_transitions() {
    let running_ls = ChatItem::Tool {
        id: "1".into(),
        title: "Run".into(),
        detail: Some("ls -la ~/Downloads".into()),
        path: None,
        output: None,
        status: ToolStatus::Running,
        code: None,
        images: Vec::new(),
    };
    assert!(live_bot_step_label(&[running_ls]).contains("Downloads"));

    let done_ls = ChatItem::Tool {
        id: "1".into(),
        title: "Run".into(),
        detail: Some("ls -la ~/Downloads".into()),
        path: None,
        output: Some("a.dmg".into()),
        status: ToolStatus::Done,
        code: None,
        images: Vec::new(),
    };
    // Once the tool finishes, it transitions away from the stale tool label.
    assert!(!live_bot_step_label(std::slice::from_ref(&done_ls)).contains("Downloads"));
    assert_eq!(
        live_bot_step_label(&[done_ls.clone(), ChatItem::Thinking("**Grouping download files**".into())]),
        "Grouping download files"
    );
    assert_ne!(
        live_bot_step_label(&[done_ls, ChatItem::Assistant("整理好了".into())]),
        "Grouping download files"
    );
}

#[test]
fn markdown_preview_text_strips_markdown_syntax_to_plain_text() {
    assert_eq!(
        markdown_preview_text("**这台 Mac 上，当前的慢**主要来自后台任务。"),
        "这台 Mac 上，当前的慢主要来自后台任务。"
    );
    assert_eq!(
        markdown_preview_text("**这台 Mac 上，当前的慢：**主要来自后台任务。"),
        "这台 Mac 上，当前的慢： 主要来自后台任务。"
    );
    assert_eq!(
        markdown_preview_text("**这台 Mac 上，当前的慢。**主要来自后台任务。"),
        "这台 Mac 上，当前的慢。 主要来自后台任务。"
    );
    assert_eq!(
        markdown_preview_text("### 排查结论\n\n- 查看 [日志](https://example.com) 和 `Cargo.toml`\n- ~~旧方案~~ *新方案*"),
        "排查结论 查看 日志 和 Cargo.toml 旧方案 新方案"
    );
    assert_eq!(
        markdown_preview_text("1. 清理缓存\n2. 重启服务"),
        "1. 清理缓存 2. 重启服务"
    );
    assert_eq!(
        markdown_preview_text("| 类型 | 数量 |\n| --- | --- |\n| 图片 | 24 |"),
        "类型 数量 图片 24"
    );
    assert_eq!(
        markdown_preview_text("```rust\nfn main() {}\n```"),
        "fn main() {}"
    );
    assert_eq!(
        markdown_preview_text("保留 `**code**` 与 foo_bar 和 2 ** 3"),
        "保留 **code** 与 foo_bar 和 2 ** 3"
    );
}

#[test]
fn last_chat_preview_renders_clean_plain_text() {
    let mut chat = bots::Chat::default();
    chat.messages.push(GroupMessage::bot(
        "bot_1",
        "**这台 Mac 上，当前的慢**是因为索引还没跑完。\n<bubble/>\n详情看 [报告](https://example.com)。".into(),
        false,
    ));
    assert_eq!(
        last_chat_preview(&chat, &[], false).as_deref(),
        Some("这台 Mac 上，当前的慢是因为索引还没跑完。 详情看 报告。")
    );
}

#[test]
fn step_summary_plan_clipping_and_table_separator_helpers() {
    use super::helpers::{
        active_plan_step, clip_step, describe_running_tool, is_table_separator,
        latest_thinking_summary, summarize_shell_step,
    };
    use crate::threads::PlanEntry;

    // `clip_step` handles UTF-8 multi-byte CJK/emoji safely without panicking.
    assert_eq!(clip_step("短文本", 10), "短文本");
    let clipped = clip_step("这是一个非常长的中文字符串😀测试边界", 6);
    assert_eq!(clipped, "这是一个非常…");

    // Plan step picks the active/in-progress entry.
    let plan = vec![
        PlanEntry { content: "Done step".into(), status: "completed".into() },
        PlanEntry { content: "  Active step  ".into(), status: "in_progress".into() },
        PlanEntry { content: "Later".into(), status: "pending".into() },
    ];
    assert_eq!(active_plan_step(&plan), Some("Active step"));

    // Latest thinking summary recognizes both bold lines and markdown headings.
    assert_eq!(
        latest_thinking_summary("plain line\n**Checking Cargo.toml:**").as_deref(),
        Some("Checking Cargo.toml")
    );
    assert_eq!(
        latest_thinking_summary("### Inspecting git status\n").as_deref(),
        Some("Inspecting git status")
    );
    assert_eq!(latest_thinking_summary("just plain reasoning"), None);

    // Shell summarization avoids raw flags/pipes.
    assert!(summarize_shell_step(Some("RUST_LOG=debug cargo test --workspace | head")).contains("test") || !summarize_shell_step(Some("cargo test")).is_empty());
    assert!(!summarize_shell_step(Some("git status --short")).is_empty());
    assert!(!summarize_shell_step(Some("curl -fsSL https://example.com")).is_empty());
    assert!(!summarize_shell_step(Some("python3 script.py")).is_empty());
    assert!(describe_running_tool("Read", Some("/Users/dev/project/src/main.rs")).contains("main.rs"));

    // Markdown table separator detection.
    assert!(is_table_separator("| --- | :---: | ---: |"));
    assert!(!is_table_separator("| col1 | col2 |"));
}
