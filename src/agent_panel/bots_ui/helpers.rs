//! Pure formatting, markdown preview, mention query, and bubble layout helpers for bot chats.

use super::*;

pub(in crate::agent_panel) fn has_mention_query(text: &str, cursor: usize) -> bool {
    mention_query(text, cursor).is_some()
}

/// The mention being typed before the caret, with its range in UTF-8 bytes.
pub(super) fn mention_query(text: &str, cursor: usize) -> Option<(Range<usize>, &str)> {
    let prefix = text.get(..cursor)?;
    let (at, marker) = prefix.char_indices().rev().find(|&(_, c)| matches!(c, '@' | '＠'))?;
    // Match the router's boundary and keep email addresses out of the menu.
    if prefix[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
        return None;
    }
    let query = &prefix[at + marker.len_utf8()..];
    (!query.contains(char::is_whitespace)).then_some((at..cursor, query))
}

/// User bubble background + foreground colors, matching the active bot's theme
/// color (falling back to Grok-style blue for group chats and legacy emojis).
pub(super) fn user_bubble_palette(bot: Option<&Bot>, dark: bool) -> (Hsla, Hsla) {
    let white: Hsla = rgb(0xffffff).into();
    let ink: Hsla = rgb(0x18181b).into();
    let default_blue: Hsla = rgb(0x1d7cf2).into();
    let Some((_, color)) = bot.and_then(|b| crate::bot_avatars::parse(&b.avatar)) else {
        return (default_blue, white);
    };
    match color.id {
        "yellow" => (rgb(color.rgb).into(), ink),
        "ink" => (rgb(if dark { 0x3f3f46 } else { 0x18181b }).into(), white),
        "blue" => (default_blue, white),
        _ => (rgb(color.rgb).into(), white),
    }
}

/// Compact sender identity shown above a bot's bubbles in a group chat.
pub(super) fn bot_sender_header(bot: Option<&Bot>, cx: &App) -> Div {
    let (avatar, id, name) = bot.map_or(("❔", "removed", t("Removed bot")), |b| {
        (b.avatar.as_str(), b.id.as_str(), b.name.as_str())
    });
    bot_sender_identity(bots::avatar(avatar, id, px(20.), cx), name.to_owned(), cx)
}

pub(super) fn bot_sender_identity(avatar: impl IntoElement, name: String, cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(avatar)
        .child(
            div()
                .text_size(rems(0.88))
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(name),
        )
}

/// Concise, dynamically updating status for an active bot turn. Inspects the
/// latest chronological event first so the label transitions naturally across
/// thinking, specific tool actions, analyzing results and replying.
pub(super) fn live_bot_step_label(items: &[ChatItem]) -> String {
    // 1. Any currently running tool takes priority.
    if let Some((title, detail)) = items.iter().rev().find_map(|item| match item {
        ChatItem::Tool { title, detail, status: ToolStatus::Running, .. } => {
            Some((title.as_str(), detail.as_deref()))
        }
        _ => None,
    }) {
        return describe_running_tool(title, detail);
    }

    // 2. Otherwise inspect the newest meaningful item in the turn so finished
    // tools don't keep showing a stale "Running" label.
    for item in items.iter().rev() {
        match item {
            ChatItem::Assistant(text) if !text.trim().is_empty() && !bots::is_pass(text) => {
                return t("Replying…").to_string();
            }
            ChatItem::Thinking(text) => {
                if let Some(summary) = latest_thinking_summary(text) {
                    return clip_step(&summary, 40);
                }
                return t("Thinking…").to_string();
            }
            ChatItem::Plan(entries) => {
                if let Some(step) = active_plan_step(entries) {
                    return clip_step(step, 40);
                }
            }
            ChatItem::Tool { .. } => {
                if let Some(step) = items.iter().rev().find_map(|i| match i {
                    ChatItem::Plan(entries) => active_plan_step(entries),
                    _ => None,
                }) {
                    return clip_step(step, 40);
                }
                return t("Analyzing results…").to_string();
            }
            _ => {}
        }
    }

    t("Thinking…").to_string()
}

pub(super) fn active_plan_step(entries: &[crate::threads::PlanEntry]) -> Option<&str> {
    entries
        .iter()
        .find(|e| matches!(e.status.as_str(), "in_progress" | "running" | "active"))
        .map(|e| e.content.trim())
        .filter(|s| !s.is_empty())
}

/// Extract the latest bold/heading summary phrase from a thinking stream
/// (e.g. `**Checking Downloads folder**` or `### Listing files`).
pub(super) fn latest_thinking_summary(text: &str) -> Option<String> {
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("**").and_then(|s| s.strip_suffix("**")) {
            let inner = rest.trim().trim_end_matches([':', '：']);
            if !inner.is_empty() && inner.chars().count() <= 60 {
                return Some(inner.to_string());
            }
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            let heading = trimmed[hashes + 1..].trim();
            if !heading.is_empty() {
                return Some(heading.to_string());
            }
        }
    }
    None
}

pub(super) fn describe_running_tool(title: &str, detail: Option<&str>) -> String {
    if title == "Run" {
        return summarize_shell_step(detail);
    }
    let brief_detail: Option<String> = match title {
        "Read" | "Edit" | "View image" => detail
            .and_then(|d| d.lines().next())
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .and_then(|d| std::path::Path::new(d).file_name())
            .map(|name| name.to_string_lossy().into_owned()),
        _ => detail
            .and_then(|d| d.lines().next())
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|d| clip_step(d, 26)),
    };
    let (_, line) = super::super::tool_line(title, brief_detail.as_deref(), true, None);
    if !line.trim().is_empty() {
        clip_step(line.trim(), 44)
    } else {
        t("Working…").to_string()
    }
}

/// Turn a shell command line into a concise, human-friendly step description
/// without dumping raw flags or long pipelines.
pub(super) fn summarize_shell_step(detail: Option<&str>) -> String {
    let Some(raw) = detail.and_then(|d| d.lines().next()).map(str::trim).filter(|d| !d.is_empty()) else {
        return super::super::tool_line("Run", None, true, None).1;
    };
    // Look at the leading command segment before any pipe/chain.
    let seg = raw.split(&['|', ';'][..]).next().unwrap_or(raw).trim();
    let seg = seg.split("&&").next().unwrap_or(seg).trim();
    let mut tokens = seg.split_whitespace();
    // Skip leading `cd ...` or env assignments like `FOO=1`.
    let mut cmd = tokens.next().unwrap_or("");
    while cmd.contains('=') && !cmd.starts_with('-') {
        cmd = tokens.next().unwrap_or("");
    }
    let base = std::path::Path::new(cmd)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| cmd.to_string());
    let args: Vec<&str> = tokens.collect();
    let first_arg = args
        .iter()
        .copied()
        .find(|a| !a.starts_with('-') && !a.starts_with('>'))
        .map(|a| a.trim_matches(|c| c == '"' || c == '\''))
        .filter(|a| !a.is_empty());
    let arg_name = |arg: &str| {
        std::path::Path::new(arg.trim_end_matches('/'))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty() && n != "." && n != "~")
    };

    match base.as_str() {
        "ls" | "find" | "tree" | "fd" => match first_arg.and_then(arg_name) {
            Some(name) => tf("Listing {detail}", &[("detail", clip_step(&name, 24))]),
            None => t("Listing files").to_string(),
        },
        "rg" | "grep" | "ag" | "ack" => {
            let query = first_arg.map(|q| clip_step(q, 20));
            super::super::tool_line("Search", query.as_deref(), true, None).1
        }
        "cat" | "head" | "tail" | "bat" | "less" => {
            let file = first_arg.and_then(arg_name);
            super::super::tool_line("Read", file.as_deref(), true, None).1
        }
        "curl" | "wget" => t("Fetching web data").to_string(),
        "git" => t("Checking git status").to_string(),
        "du" | "df" | "stat" | "wc" => t("Checking file stats").to_string(),
        "pytest" => t("Running tests").to_string(),
        "cargo" | "npm" | "pnpm" | "yarn" | "go" => match first_arg {
            Some("test") => t("Running tests").to_string(),
            Some("build" | "check" | "clippy" | "run") => t("Building project").to_string(),
            _ => super::super::tool_line("Run", Some(&clip_step(&base, 24)), true, None).1,
        },
        "python" | "python3" | "node" | "ruby" | "osascript" | "sh" | "bash" | "zsh" => {
            t("Running script").to_string()
        }
        "" => super::super::tool_line("Run", None, true, None).1,
        other => {
            let label = match first_arg.and_then(arg_name) {
                Some(target) => format!("{other} {target}"),
                None => other.to_string(),
            };
            super::super::tool_line("Run", Some(&clip_step(&label, 24)), true, None).1
        }
    }
}

pub(super) fn clip_step(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…", text[..cut].trim_end()),
        None => text.to_string(),
    }
}

/// Collect all visible assistant bubble segments emitted in chronological order
/// during a turn. Text separated by tool calls stays in separate bubbles so
/// pre-tool progress messages remain visible both while working and once done.
pub(super) fn turn_bubbles(items: &[ChatItem]) -> Vec<String> {
    let mut bubbles = Vec::new();
    let mut chunk: Vec<&str> = Vec::new();
    let flush = |chunk: &mut Vec<&str>, bubbles: &mut Vec<String>| {
        if chunk.is_empty() {
            return;
        }
        let joined = chunk.join("\n\n");
        chunk.clear();
        let cleaned = super::super::without_control_lines_for_bubbles(&joined);
        if cleaned.trim().is_empty() || bots::is_pass(&cleaned) {
            return;
        }
        bubbles.extend(bots::split_bubbles(&cleaned));
    };
    for item in items {
        match item {
            ChatItem::Assistant(text) if crate::threads::provider_error(text).is_none() => {
                if !text.trim().is_empty() {
                    chunk.push(text.as_str());
                }
            }
            ChatItem::Tool { .. } | ChatItem::Approval { .. } | ChatItem::Question { .. } => {
                flush(&mut chunk, &mut bubbles);
            }
            _ => {}
        }
    }
    flush(&mut chunk, &mut bubbles);
    bubbles
}

pub(super) fn prepare_reply_bubbles(
    bubbles: &mut Vec<String>,
    workspace: Option<&Path>,
    remote: bool,
    scope: super::super::TurnGenerationScope,
    images: &mut Vec<PathBuf>,
    files: &mut Vec<PathBuf>,
) {
    use markdown::{ParseOptions, mdast::Node, to_mdast};

    fn add_image_preview(
        url: &str,
        workspace: Option<&Path>,
        remote: bool,
        scope: super::super::TurnGenerationScope,
        images: &mut Vec<PathBuf>,
    ) -> bool {
        if remote {
            return false;
        }
        let Some(path) = workspace
            .and_then(|workspace| crate::style::local_path(url, Some(workspace)))
            .filter(|path| super::super::is_image_path(path) && path.is_file() && super::super::cached_image_dimensions(path).is_some())
        else {
            return false;
        };
        if super::super::contains_file_path(images, &path, false) {
            return true;
        }
        if !scope.produced_local_file(&path) {
            return false;
        }
        images.push(path);
        true
    }

    fn add_file_card(
        url: &str,
        workspace: Option<&Path>,
        remote: bool,
        scope: super::super::TurnGenerationScope,
        files: &mut Vec<PathBuf>,
    ) {
        if remote {
            return;
        }
        if let Some(resolved) = crate::style::resolve_file_link(url, workspace, false)
            && !resolved.has_line_anchor
            && !super::super::is_image_path(&resolved.path)
            && super::super::is_deliverable_extension(&resolved.path)
            && scope.produced_local_file(&resolved.path)
        {
            super::super::push_unique_file(files, resolved.path, false);
        }
    }

    fn inspect(
        node: &Node,
        workspace: Option<&Path>,
        remote: bool,
        scope: super::super::TurnGenerationScope,
        images: &mut Vec<PathBuf>,
        files: &mut Vec<PathBuf>,
        edits: &mut Vec<(Range<usize>, String)>,
    ) -> bool {
        match node {
            Node::Image(image) => {
                let previewed = add_image_preview(&image.url, workspace, remote, scope, images);
                let local = image.url.starts_with("file://")
                    || Path::new(&image.url).is_absolute()
                    || url::Url::parse(&image.url).is_err();
                if (previewed || local) && let Some(position) = &image.position {
                    // Show images generated by this turn below the reply; turn
                    // existing workspace images into clickable links instead of
                    // dumping them as thumbnails, and keep alt text if missing.
                    let replacement = if previewed {
                        String::new()
                    } else if !remote
                        && let Some(existing) = workspace
                            .and_then(|w| crate::style::local_path(&image.url, Some(w)))
                            .filter(|p| p.is_file())
                    {
                        let label = if !image.alt.trim().is_empty() {
                            image.alt.trim().to_string()
                        } else {
                            existing
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| image.url.clone())
                        };
                        format!("[{label}]({})", image.url)
                    } else {
                        image.alt.trim().to_string()
                    };
                    let visible = !replacement.is_empty();
                    edits.push((position.start.offset..position.end.offset, replacement));
                    return visible;
                }
                true
            }
            Node::Text(text) => !text.value.trim().is_empty(),
            Node::Html(html) if html.value.trim().strip_prefix("<!--")
                .and_then(|comment| comment.split_once("-->"))
                .is_some_and(|(_, rest)| rest.trim().is_empty()) => false,
            Node::Break(_) | Node::Definition(_) | Node::FootnoteDefinition(_) => false,
            node => {
                if let Node::Link(link) = node
                    && !add_image_preview(&link.url, workspace, remote, scope, images) {
                        add_file_card(&link.url, workspace, remote, scope, files);
                    }
                let Some(children) = node.children() else { return true };
                let mut visible = false;
                for child in children {
                    visible |= inspect(child, workspace, remote, scope, images, files, edits);
                }
                visible
            }
        }
    }

    bubbles.retain_mut(|bubble| {
        if bubble.trim().is_empty() || bots::is_pass(bubble) {
            return false;
        }
        if !bubble.contains(['[', '<', '>', '&']) {
            return true;
        }
        let Ok(root) = to_mdast(bubble, &ParseOptions::gfm()) else { return true };
        let mut edits = Vec::new();
        if !inspect(&root, workspace, remote, scope, images, files, &mut edits) {
            return false;
        }
        for (range, replacement) in edits.into_iter().rev() {
            bubble.replace_range(range, &replacement);
        }
        !bubble.trim().is_empty()
    });
}

/// Tables and fenced code blocks rely on the parent bubble's width rather than
/// expanding a shrink-wrapped flex item; give those bubbles full max width so
/// table columns never collapse into a narrow strip.
pub(super) fn needs_wide_bubble(segment: &str) -> bool {
    let mut saw_pipe_line = false;
    for line in segment.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            return true;
        }
        if trimmed.contains('|') {
            if saw_pipe_line && is_table_separator(trimmed) {
                return true;
            }
            saw_pipe_line = true;
        } else {
            saw_pipe_line = false;
        }
    }
    false
}

pub(super) fn is_table_separator(trimmed: &str) -> bool {
    let inner = trimmed.trim_matches('|').trim();
    !inner.is_empty()
        && inner.contains('-')
        && inner
            .chars()
            .all(|c| c == '-' || c == ':' || c == '|' || c.is_whitespace())
}

pub(super) fn render_markdown_bubble(
    id: impl Into<ElementId>,
    segment: &str,
    in_row: bool,
    machine: Option<String>,
    workspace: Option<&Path>,
    panel: WeakEntity<AgentPanel>,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let wide = needs_wide_bubble(segment);
    let md = super::super::bind_markdown_links(
        crate::style::markdown(id, segment.to_string(), cx).selectable(true),
        panel,
        machine,
        workspace.map(Path::to_path_buf),
    );
    div()
        .map(|this| {
            if wide {
                if in_row {
                    this.flex_1().min_w_0().max_w(relative(0.84))
                } else {
                    this.w_full().min_w_0().max_w(relative(0.84))
                }
            } else {
                this.max_w(relative(0.80))
            }
        })
        .px(px(14.))
        .py(px(10.))
        .rounded(px(16.))
        .bg(theme.secondary)
        .text_size(TEXT)
        .line_height(relative(1.6))
        .child(if wide {
            div().w_full().min_w_0().child(md).into_any_element()
        } else {
            md.into_any_element()
        })
}

/// Flatten Markdown into a single-line plain-text snippet for sidebar previews.
pub(super) fn markdown_preview_text(text: &str) -> String {
    use markdown::{ParseOptions, mdast::Node, to_mdast};
    use std::sync::LazyLock;

    fn preview_slice(text: &str) -> &str {
        const SOFT_LIMIT: usize = 512;
        const HARD_LIMIT: usize = 1024;
        for (ix, (byte, ch)) in text.char_indices().enumerate() {
            if ix >= SOFT_LIMIT && ch == '\n' {
                return &text[..byte];
            }
            if ix == HARD_LIMIT {
                return &text[..byte];
            }
        }
        text
    }

    fn push_space(out: &mut String) {
        if !out.is_empty() && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
    }

    fn strip_unparsed_inline_markers(text: &str) -> String {
        static STRONG: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"\*\*([^\s*\r\n](?:[^*\r\n]*[^\s*\r\n])?)\*\*").unwrap()
        });
        static STRIKE: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"~~([^\s~\r\n](?:[^~\r\n]*[^\s~\r\n])?)~~").unwrap()
        });
        let s = STRONG.replace_all(text, "$1");
        STRIKE.replace_all(&s, "$1").into_owned()
    }

    fn strip_html_tags(html: &str) -> String {
        let mut out = String::with_capacity(html.len());
        let mut in_tag = false;
        for ch in html.chars() {
            match ch {
                '<' => {
                    in_tag = true;
                    push_space(&mut out);
                }
                '>' if in_tag => in_tag = false,
                _ if !in_tag => out.push(ch),
                _ => {}
            }
        }
        out
    }

    fn collect(node: &Node, out: &mut String) {
        match node {
            Node::Text(t) => out.push_str(&strip_unparsed_inline_markers(&t.value)),
            Node::InlineCode(c) => out.push_str(&c.value),
            Node::Code(c) => {
                push_space(out);
                out.push_str(&c.value);
                push_space(out);
            }
            Node::Image(img) => {
                let alt = img.alt.trim();
                if !alt.is_empty() {
                    out.push_str(alt);
                } else {
                    push_space(out);
                    out.push_str(&format!("[{}]", t("Image")));
                    push_space(out);
                }
            }
            Node::ImageReference(img) => {
                let alt = img.alt.trim();
                if !alt.is_empty() {
                    out.push_str(alt);
                } else {
                    push_space(out);
                    out.push_str(&format!("[{}]", t("Image")));
                    push_space(out);
                }
            }
            Node::Break(_) => push_space(out),
            Node::Html(h) => {
                let trimmed = h.value.trim_start();
                if trimmed.len() >= 3 && trimmed[..3].eq_ignore_ascii_case("<br") {
                    push_space(out);
                } else {
                    let stripped = strip_html_tags(&h.value);
                    let trimmed = stripped.trim();
                    if !trimmed.is_empty() {
                        push_space(out);
                        out.push_str(trimmed);
                        push_space(out);
                    }
                }
            }
            Node::ThematicBreak(_)
            | Node::Definition(_)
            | Node::FootnoteDefinition(_)
            | Node::FootnoteReference(_) => {}
            Node::List(list) => {
                let mut index = list.start.unwrap_or(1);
                for item in &list.children {
                    let mut item_text = String::new();
                    collect(item, &mut item_text);
                    let item_text = item_text.trim();
                    if !item_text.is_empty() {
                        push_space(out);
                        if list.ordered {
                            out.push_str(&format!("{index}. "));
                            index += 1;
                        }
                        out.push_str(item_text);
                        push_space(out);
                    }
                }
            }
            Node::Strong(_)
            | Node::Emphasis(_)
            | Node::Delete(_)
            | Node::Link(_)
            | Node::LinkReference(_) => {
                if let Some(children) = node.children() {
                    for child in children {
                        collect(child, out);
                    }
                }
            }
            _ => {
                if let Some(children) = node.children() {
                    for child in children {
                        let is_block = !matches!(
                            child,
                            Node::Text(_)
                                | Node::InlineCode(_)
                                | Node::Strong(_)
                                | Node::Emphasis(_)
                                | Node::Delete(_)
                                | Node::Link(_)
                                | Node::LinkReference(_)
                                | Node::Image(_)
                                | Node::ImageReference(_)
                                | Node::Break(_)
                                | Node::Html(_)
                                | Node::FootnoteReference(_)
                        );
                        if is_block {
                            push_space(out);
                        }
                        collect(child, out);
                        if is_block {
                            push_space(out);
                        }
                    }
                }
            }
        }
    }

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let slice = preview_slice(trimmed);
    {
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};
        static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock()
            && let Some(hit) = guard.get(slice)
        {
            return hit.clone();
        }
        let normalized = crate::style::normalize_markdown_bold(slice);
        let plain = match to_mdast(&normalized, &ParseOptions::gfm()) {
            Ok(root) => {
                let mut out = String::with_capacity(normalized.len());
                collect(&root, &mut out);
                out
            }
            Err(_) => strip_unparsed_inline_markers(&normalized),
        };
        let result = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Ok(mut guard) = cache.lock() {
            if guard.len() > 256 {
                guard.clear();
            }
            guard.insert(slice.to_string(), result.clone());
        }
        result
    }
}

/// One-line snippet of the latest visible message in a bot or group chat.
pub(super) fn last_chat_preview(chat: &bots::Chat, members: &[Bot], is_group: bool) -> Option<String> {
    for message in chat.messages.iter().rev() {
        if message.work_only() {
            continue;
        }
        let collapsed = if message.error {
            super::super::display_error(&message.text)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            markdown_preview_text(&super::super::without_control_lines(&message.text))
        };
        let body = if !collapsed.is_empty() {
            collapsed
        } else if !message.images.is_empty() {
            format!("[{}]", t("Image"))
        } else {
            continue;
        };
        let line = if is_group {
            if let Some(name) = message
                .from
                .as_deref()
                .and_then(|id| members.iter().find(|b| b.id == id))
                .map(|b| b.name.as_str())
            {
                format!("{name}: {body}")
            } else {
                body
            }
        } else {
            body
        };
        return Some(line.chars().take(120).collect());
    }
    None
}

