//! Turn grouping, generated-link extraction, attachment helpers, and status badges.

use super::*;

/// How the transcript lays out: single items, or runs of tool calls.
#[derive(Debug, PartialEq)]
pub(super) enum Block {
    Single(usize),
    Group(Vec<usize>),
    /// Images the agent generated one after another, shown side by side.
    Gallery(Vec<usize>),
}

/// Approved permission requests and turn markers leave no visible trace.
pub(super) fn is_hidden(item: &ChatItem) -> bool {
    matches!(item, ChatItem::Approval { decision: Some(d), .. } if d != "deny")
        || matches!(item, ChatItem::TurnEnd { .. })
}

pub(super) fn is_step(item: &ChatItem) -> bool {
    matches!(item, ChatItem::Tool { .. } | ChatItem::Thinking(_)) || is_hidden(item)
}

pub(super) fn is_tool_run(item: &ChatItem) -> bool {
    matches!(item, ChatItem::Tool { .. }) || is_hidden(item)
}

/// Fold runs of two or more tool calls (with settled approvals in between)
/// into groups; thinking stays outside groups so each reasoning phase remains
/// visible as a milestone during long turns. Hidden items outside a group are
/// dropped.
pub(super) fn group_items(items: &[ChatItem], ixs: &[usize]) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    let flush = |run: &mut Vec<usize>, blocks: &mut Vec<Block>| {
        let tools = run
            .iter()
            .filter(|&&ix| matches!(items[ix], ChatItem::Tool { .. }))
            .count();
        if tools >= 2 {
            blocks.push(Block::Group(std::mem::take(run)));
        } else {
            blocks.extend(
                run.drain(..)
                    .filter(|&ix| !is_hidden(&items[ix]))
                    .map(Block::Single),
            );
        }
    };
    for &ix in ixs {
        if is_generated_image(&items[ix]) {
            flush(&mut run, &mut blocks);
            match blocks.last_mut() {
                Some(Block::Gallery(gallery)) => gallery.push(ix),
                _ => blocks.push(Block::Gallery(vec![ix])),
            }
        } else if is_tool_run(&items[ix]) {
            run.push(ix);
        } else {
            flush(&mut run, &mut blocks);
            blocks.push(Block::Single(ix));
        }
    }
    flush(&mut run, &mut blocks);
    blocks
}

/// One finished turn: the work before the agent's final message, folded
/// under "Worked for …", and what stays in view.
#[derive(Clone)]
pub(super) struct Turn {
    /// The user's message, if the turn has one.
    pub(super) user: Option<usize>,
    pub(super) work: Vec<usize>,
    /// Final message, errors, plans, pending approvals, handoffs.
    pub(super) visible: Vec<usize>,
    pub(super) ms: Option<u64>,
    pub(super) end: Option<usize>,
}

impl Turn {
    pub(super) fn from_body(items: &[ChatItem], user: Option<usize>, body: &[usize]) -> Self {
        let end = body.iter().find_map(|&ix| match items[ix] {
            ChatItem::TurnEnd { ms, .. } => Some((ix, ms)),
            _ => None,
        });
        // The final message is the last thing the agent said after its last tool.
        let last_tool = body.iter().rposition(|&ix| matches!(items[ix], ChatItem::Tool { .. }));
        let final_message = body
            .iter()
            .rposition(|&ix| matches!(items[ix], ChatItem::Assistant(_)))
            .filter(|&pos| last_tool.is_none_or(|tool| pos > tool));
        let (mut work, mut visible) = (Vec::new(), Vec::new());
        for (pos, &ix) in body.iter().enumerate() {
            let stays = Some(pos) == final_message
                || matches!(
                    items[ix],
                    ChatItem::Error(_) | ChatItem::Plan(_) | ChatItem::Handoff { .. } | ChatItem::Question { .. }
                )
                || matches!(items[ix], ChatItem::Approval { decision: None, .. })
                || is_generated_image(&items[ix]);
            if stays { visible.push(ix) } else { work.push(ix) }
        }
        Self {
            user,
            work,
            visible,
            ms: end.and_then(|(_, ms)| ms),
            end: end.map(|(ix, _)| ix),
        }
    }

    pub(super) fn member_work(items: &[ChatItem], range: std::ops::Range<usize>) -> Option<Self> {
        // A member's user message contains its private prompt. Its published
        // answer and error are already represented by the chat message.
        let indices: Vec<_> = (range.start..range.end.min(items.len()))
            .filter(|&ix| !matches!(items[ix], ChatItem::User(_) | ChatItem::Assistant(_) | ChatItem::Error(_)))
            .collect();
        indices.iter().any(|&ix| !is_hidden(&items[ix])).then(|| Self::from_body(items, None, &indices))
    }

    pub(super) fn copyable_answer(&self, items: &[ChatItem]) -> Option<(usize, String)> {
        self.visible.iter().rev().find_map(|&ix| {
            let ChatItem::Assistant(text) = &items[ix] else { return None };
            let text = without_control_lines(text);
            (!text.trim().is_empty()).then(|| (ix, text.into_owned()))
        })
    }
}

/// An image the agent made: the answer itself, so it stays in view.
pub(super) fn is_generated_image(item: &ChatItem) -> bool {
    !generated_images(item).is_empty()
}

/// The images a "Generate image" call made. One saved before oversized
/// images fell back to their file has none, but its output names the file.
pub(super) fn generated_images(item: &ChatItem) -> Vec<PathBuf> {
    let ChatItem::Tool { title, images, output, .. } = item else {
        return Vec::new();
    };
    if title != "Generate image" {
        return Vec::new();
    }
    if !images.is_empty() {
        return images.clone();
    }
    let saved = PathBuf::from(output.as_deref().unwrap_or_default().trim());
    if saved.is_absolute() && is_image_path(&saved) && saved.is_file() {
        vec![saved]
    } else {
        Vec::new()
    }
}

/// A while in a few words: 45 s, 12 min, 1 h 12 min.
pub(super) fn idle_text(secs: u64) -> String {
    match secs {
        0..60 => tf("{s}s idle", &[("s", secs.to_string())]),
        60..3600 => tf("{m}m idle", &[("m", (secs / 60).to_string())]),
        _ => tf("{h}h {m}m idle", &[("h", (secs / 3600).to_string()), ("m", (secs % 3600 / 60).to_string())]),
    }
}

/// What a missed cache cost, in a sentence.
pub(super) fn cache_miss_text(sent: u64, why: CacheMiss) -> String {
    let tokens = format_tokens(sent);
    match why {
        CacheMiss::Expired { idle } => tf(
            "The cache had expired when this turn started ({idle} after the last one): {tokens} tokens were sent again in full.",
            &[("idle", idle_text(idle)), ("tokens", tokens)],
        ),
        CacheMiss::Switched => tf(
            "The agent or model changed, so the cache was not used: {tokens} tokens were sent again in full.",
            &[("tokens", tokens)],
        ),
        CacheMiss::Missed { idle: Some(idle) } => tf(
            "This turn missed the cache ({idle} after the last one): {tokens} tokens were sent again in full.",
            &[("idle", idle_text(idle)), ("tokens", tokens)],
        ),
        CacheMiss::Missed { idle: None } => tf(
            "This turn missed the cache: {tokens} tokens were sent again in full.",
            &[("tokens", tokens)],
        ),
    }
}

/// Read an image's header dimensions with an in-memory cache so repeated GPUI
/// renders do not hit the filesystem.
pub(super) fn cached_image_dimensions(path: &std::path::Path) -> Option<(u32, u32)> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u32, u32)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(dims) = guard.get(path)
    {
        return Some(*dims);
    }
    let dims = image::image_dimensions(path).ok().filter(|&(w, h)| w > 0 && h > 0)?;
    if let Ok(mut guard) = cache.lock() {
        if guard.len() > 512 {
            guard.clear();
        }
        guard.insert(path.to_path_buf(), dims);
    }
    Some(dims)
}

pub(super) fn fit_image_dimensions(dims: (u32, u32), max_w: f32, max_h: f32) -> (f32, f32) {
    let (w, h) = (dims.0 as f32, dims.1 as f32);
    let scale = (max_w / w).min(max_h / h).min(1.0);
    ((w * scale).round().max(24.), (h * scale).round().max(24.))
}

/// Wire Markdown links so:
/// - local or remote file links open in the right-hand Preview surface;
/// - local directories reveal in Finder / File Explorer;
/// - web links from a remote device (or localhost) open in the right-hand
///   Browser surface backed by that device;
/// - other local web URLs open in the system browser.
pub(super) fn bind_markdown_links(
    md: gpui_kit::component::text::TextView,
    panel: WeakEntity<AgentPanel>,
    machine: Option<String>,
    workspace: Option<PathBuf>,
) -> gpui_kit::component::text::TextView {
    let remote = machine.is_some();
    md.on_link_click(move |url, _, _, cx| {
        if let Some(resolved) = crate::style::resolve_file_link(url, workspace.as_deref(), remote) {
            let _ = panel.update(cx, |_, cx| {
                cx.emit(AgentPanelEvent::OpenFile {
                    machine: machine.clone(),
                    path: resolved.path.clone(),
                });
            });
        } else if !remote && let Some(path) = crate::style::local_path(url, workspace.as_deref()) {
            cx.reveal_path(&path);
        } else if is_web_url(url) && (remote || is_loopback_url(url)) {
            let _ = panel.update(cx, |_, cx| {
                cx.emit(AgentPanelEvent::OpenUrl {
                    machine: machine.clone(),
                    url: url.to_string(),
                });
            });
        } else {
            cx.open_url(url);
        }
    })
}

pub(super) fn is_web_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub(super) fn is_loopback_url(url: &str) -> bool {
    crate::browser_host::is_loopback_url(url)
}

pub(super) fn contains_file_path(list: &[PathBuf], candidate: &std::path::Path, remote: bool) -> bool {
    if list.iter().any(|existing| existing == candidate) {
        return true;
    }
    if !remote
        && let Ok(canon) = candidate.canonicalize()
    {
        return list.iter().any(|existing| existing.canonicalize().is_ok_and(|c| c == canon));
    }
    false
}

pub(super) fn push_unique_file(list: &mut Vec<PathBuf>, candidate: PathBuf, remote: bool) {
    if !contains_file_path(list, &candidate, remote) {
        list.push(candidate);
    }
}

/// Evidence for whether a local file or image linked in a reply was actually
/// generated by the current turn (rather than an existing workspace file merely
/// read or mentioned).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TurnGenerationScope {
    /// Whether this turn executed a completed tool capable of creating or
    /// writing files (e.g. a non-read-only shell `Run` or custom generator).
    pub has_mutating_tool: bool,
    /// Inclusive Unix-second timestamp window `[start, end]` for files written
    /// during this turn.
    pub window: Option<(u64, u64)>,
}

impl TurnGenerationScope {
    pub(super) fn from_slice(
        slice: &[ChatItem],
        end_at: Option<u64>,
        duration_ms: Option<u64>,
        live: bool,
    ) -> Self {
        let has_mutating_tool = slice.iter().any(is_mutating_tool_item);
        let window = turn_time_window(end_at, duration_ms, live);
        Self {
            has_mutating_tool,
            window,
        }
    }

    pub(super) fn from_turn(
        items: &[ChatItem],
        work_ixs: &[usize],
        end_at: Option<u64>,
        duration_ms: Option<u64>,
        live: bool,
    ) -> Self {
        let has_mutating_tool = work_ixs
            .iter()
            .filter_map(|&ix| items.get(ix))
            .any(is_mutating_tool_item);
        let window = turn_time_window(end_at, duration_ms, live);
        Self {
            has_mutating_tool,
            window,
        }
    }

    pub(super) fn matches_mtime(&self, secs: u64) -> bool {
        let Some((start, end)) = self.window else {
            return false;
        };
        self.has_mutating_tool && secs >= start && secs <= end
    }

    /// True only when this turn ran a mutating tool AND `path` is an existing
    /// local file whose modification time falls inside this turn's time window.
    pub(super) fn produced_local_file(&self, path: &std::path::Path) -> bool {
        if !self.has_mutating_tool || self.window.is_none() {
            return false;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let Ok(modified) = meta.modified() else {
            return false;
        };
        let Ok(secs) = modified
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
        else {
            return false;
        };
        self.matches_mtime(secs)
    }
}

pub(super) fn turn_time_window(end_at: Option<u64>, duration_ms: Option<u64>, live: bool) -> Option<(u64, u64)> {
    if let Some(end_secs) = end_at {
        // Round duration up to whole seconds + 1s for filesystem timestamp granularity.
        let dur_secs = duration_ms.map(|ms| ms.div_ceil(1000)).unwrap_or(60);
        let start = end_secs.saturating_sub(dur_secs.saturating_add(1));
        let end = end_secs.saturating_add(2);
        return Some((start, end));
    }
    if live {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        return Some((now.saturating_sub(300), now.saturating_add(5)));
    }
    None
}

pub(super) fn is_readonly_shell_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Redirections, subshells writing files, or `tee` can create files.
    if trimmed.contains('>') || trimmed.contains("| tee") || trimmed.contains("|tee") {
        return false;
    }
    let first = trimmed.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    matches!(
        first.as_str(),
        "ls" | "ll"
            | "la"
            | "dir"
            | "cat"
            | "type"
            | "get-content"
            | "get-childitem"
            | "select-string"
            | "head"
            | "tail"
            | "less"
            | "more"
            | "wc"
            | "stat"
            | "file"
            | "pwd"
            | "find"
            | "fd"
            | "rg"
            | "grep"
            | "egrep"
            | "fgrep"
            | "tree"
            | "du"
            | "df"
            | "which"
            | "where"
            | "whoami"
            | "open"
            | "xdg-open"
            | "explorer"
            | "explorer.exe"
            | "start"
    )
}

pub(super) fn is_mutating_tool_item(item: &ChatItem) -> bool {
    let ChatItem::Tool {
        title,
        detail,
        status,
        ..
    } = item
    else {
        return false;
    };
    if *status != ToolStatus::Done {
        return false;
    }
    let (canonical_title, canonical_detail) = canonical_tool(title, detail.as_deref());
    match canonical_title {
        "Read" | "Search" | "View image" | "Web" | "Update todos" => false,
        "Run" => !canonical_detail.is_some_and(is_readonly_shell_command),
        _ => true,
    }
}

/// Images explicitly produced by a completed tool (excluding read/view/observation tools).
pub(super) fn generated_tool_images(item: &ChatItem) -> Vec<PathBuf> {
    let ChatItem::Tool {
        title,
        detail,
        images,
        status,
        ..
    } = item
    else {
        return Vec::new();
    };
    if *status != ToolStatus::Done {
        return Vec::new();
    }
    let (canonical_title, _) = canonical_tool(title, detail.as_deref());
    if canonical_title == "Generate image" {
        return generated_images(item);
    }
    if matches!(
        canonical_title,
        "Read" | "View image" | "Search" | "Web" | "Computer" | "Browser" | "Update todos"
    ) {
        return Vec::new();
    }
    images.clone()
}

/// Extract local images and files linked in Markdown ONLY when `scope` confirms
/// they were created/modified during this turn.
pub(super) fn extract_generated_links(
    text: &str,
    workspace: Option<&std::path::Path>,
    scope: TurnGenerationScope,
    images_out: &mut Vec<PathBuf>,
    files_out: &mut Vec<PathBuf>,
) {
    use markdown::{ParseOptions, mdast::Node, to_mdast};

    pub(super) fn walk(
        node: &Node,
        workspace: Option<&std::path::Path>,
        scope: TurnGenerationScope,
        images_out: &mut Vec<PathBuf>,
        files_out: &mut Vec<PathBuf>,
    ) {
        match node {
            Node::Image(image) => {
                if let Some(resolved) = crate::style::resolve_file_link(&image.url, workspace, false)
                    && is_image_path(&resolved.path)
                    && scope.produced_local_file(&resolved.path)
                    && cached_image_dimensions(&resolved.path).is_some()
                {
                    push_unique_file(images_out, resolved.path, false);
                }
            }
            Node::Link(link) => {
                if let Some(resolved) = crate::style::resolve_file_link(&link.url, workspace, false)
                    && !resolved.has_line_anchor
                    && scope.produced_local_file(&resolved.path)
                {
                    if is_image_path(&resolved.path) {
                        if cached_image_dimensions(&resolved.path).is_some() {
                            push_unique_file(images_out, resolved.path, false);
                        }
                    } else if is_deliverable_extension(&resolved.path) {
                        push_unique_file(files_out, resolved.path, false);
                    }
                }
            }
            _ => {}
        }
        if let Some(children) = node.children() {
            for child in children {
                walk(child, workspace, scope, images_out, files_out);
            }
        }
    }

    if !text.contains('[') {
        return;
    }
    let Ok(root) = to_mdast(text, &ParseOptions::gfm()) else {
        return;
    };
    walk(&root, workspace, scope, images_out, files_out);
}

/// Extract non-line-anchored file link candidates from Markdown text on a
/// remote device so they can be batch-probed for mtime against `TurnGenerationScope`.
pub(super) fn extract_remote_link_candidates(
    text: &str,
    workspace: Option<&std::path::Path>,
    out: &mut Vec<PathBuf>,
) {
    use markdown::{ParseOptions, mdast::Node, to_mdast};

    pub(super) fn walk(node: &Node, workspace: Option<&std::path::Path>, out: &mut Vec<PathBuf>) {
        match node {
            Node::Image(image) => {
                if let Some(resolved) = crate::style::resolve_file_link(&image.url, workspace, true) {
                    push_unique_file(out, resolved.path, true);
                }
            }
            Node::Link(link) => {
                if let Some(resolved) = crate::style::resolve_file_link(&link.url, workspace, true)
                    && !resolved.has_line_anchor
                    && (is_image_path(&resolved.path) || is_deliverable_extension(&resolved.path))
                {
                    push_unique_file(out, resolved.path, true);
                }
            }
            _ => {}
        }
        if let Some(children) = node.children() {
            for child in children {
                walk(child, workspace, out);
            }
        }
    }

    if !text.contains('[') {
        return;
    }
    let Ok(root) = to_mdast(text, &ParseOptions::gfm()) else {
        return;
    };
    walk(&root, workspace, out);
}

/// Probe modification times (Unix seconds) for a batch of remote paths in one
/// round-trip. Supports macOS, Linux, and Windows remote hosts.
pub(super) fn probe_remote_mtimes(machine: &str, paths: &[PathBuf]) -> Vec<Option<u64>> {
    if paths.is_empty() {
        return Vec::new();
    }
    let cwd = paths[0].parent().unwrap_or(std::path::Path::new("/"));
    let path_strs: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();

    // POSIX (macOS + Linux): pass paths as positional args so spaces/quotes need no escaping.
    let mut posix_argv: Vec<&str> = vec![
        "sh",
        "-c",
        "for p in \"$@\"; do if [ -f \"$p\" ]; then stat -f %m -- \"$p\" 2>/dev/null || stat -c %Y -- \"$p\" 2>/dev/null || echo \"\"; else echo \"\"; fi; done",
        "_",
    ];
    posix_argv.extend(path_strs.iter().map(String::as_str));
    if let Ok(out) = crate::exec::run(Some(machine), cwd, &posix_argv, &[])
        && out.ok()
    {
        return parse_mtime_lines(&out.stdout, paths.len());
    }

    // Windows remote host fallback via PowerShell.
    let ps_script = "$args | ForEach-Object { if (Test-Path -LiteralPath $_ -PathType Leaf) { [DateTimeOffset]::new((Get-Item -LiteralPath $_).LastWriteTimeUtc).ToUnixTimeSeconds() } else { '' } }";
    let mut win_argv: Vec<&str> = vec!["powershell", "-NoProfile", "-Command", ps_script];
    win_argv.extend(path_strs.iter().map(String::as_str));
    if let Ok(out) = crate::exec::run(Some(machine), cwd, &win_argv, &[])
        && out.ok()
    {
        return parse_mtime_lines(&out.stdout, paths.len());
    }

    vec![None; paths.len()]
}

pub(super) fn parse_mtime_lines(stdout: &str, expected: usize) -> Vec<Option<u64>> {
    let mut results = Vec::with_capacity(expected);
    for line in stdout.lines().take(expected) {
        results.push(line.trim().parse::<u64>().ok());
    }
    results.resize(expected, None);
    results
}

pub(super) fn is_deliverable_extension(path: &std::path::Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "md" | "markdown"
            | "mdx"
            | "html"
            | "htm"
            | "svg"
            | "pdf"
            | "csv"
            | "tsv"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "key"
            | "pages"
            | "numbers"
            | "epub"
            | "txt"
            | "rtf"
    )
}

/// Extract a written/edited deliverable file path from a completed `ChatItem::Tool` item.
pub(super) fn collect_written_file_from_item(
    item: &ChatItem,
    workspace: Option<&std::path::Path>,
    remote: bool,
    out: &mut Vec<PathBuf>,
) {
    let ChatItem::Tool {
        title,
        detail,
        path,
        status,
        ..
    } = item
    else {
        return;
    };
    if *status != ToolStatus::Done {
        return;
    }
    let (canonical_title, canonical_detail) = canonical_tool(title, detail.as_deref());
    if !matches!(canonical_title, "Edit" | "Write") {
        return;
    }
    let raw = path
        .clone()
        .or_else(|| canonical_detail.map(PathBuf::from));
    let Some(mut resolved) = raw else {
        return;
    };
    if !resolved.is_absolute() {
        let Some(base) = workspace else {
            return;
        };
        resolved = base.join(resolved);
    }
    if is_image_path(&resolved) || !is_deliverable_extension(&resolved) {
        return;
    }
    if !remote && !resolved.is_file() {
        return;
    }
    push_unique_file(out, resolved, remote);
}

/// Find the deepest common parent directory of `paths`. Falls back to
/// `workspace` or the first file's parent when paths only share the filesystem root.
pub(super) fn common_parent_dir(paths: &[PathBuf], workspace: Option<&std::path::Path>) -> PathBuf {
    let mut parents = paths
        .iter()
        .map(|p| p.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(p.as_path()));
    let Some(first) = parents.next() else {
        return workspace.map(PathBuf::from).unwrap_or_default();
    };
    let mut common: Vec<std::path::Component<'_>> = first.components().collect();
    for parent in parents {
        let matched = common
            .iter()
            .zip(parent.components())
            .take_while(|(a, b)| *a == b)
            .count();
        common.truncate(matched);
        if common.is_empty() {
            break;
        }
    }
    let dir: PathBuf = common.into_iter().collect();
    if dir.as_os_str().is_empty() || dir.parent().is_none() {
        return workspace
            .map(PathBuf::from)
            .unwrap_or_else(|| first.to_path_buf());
    }
    dir
}

pub(super) fn directory_card_subtitle(
    dir: &std::path::Path,
    workspace: Option<&std::path::Path>,
    is_local: bool,
) -> String {
    if let Some(root) = workspace
        && let Ok(rel) = dir.strip_prefix(root)
    {
        if rel.as_os_str().is_empty() {
            return root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| root.display().to_string());
        }
        return rel.display().to_string();
    }
    if is_local
        && let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
        && let Ok(rel) = dir.strip_prefix(&home)
    {
        if rel.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rel.display());
    }
    dir.display().to_string()
}

/// Render clickable file cards under a message.
///
/// - 1–2 deliverable files: show individual file cards (clicking opens the file
///   in the right-hand Preview surface; local cards also offer Reveal in Finder).
/// - 3+ deliverable files: collapse into a single summary card (`xxx 等 N 个文件`)
///   whose click opens their common directory in the right-hand Files panel.
pub(super) fn render_file_cards(
    id_prefix: &'static str,
    ix: usize,
    paths: &[PathBuf],
    machine: Option<String>,
    workspace: Option<&std::path::Path>,
    panel: WeakEntity<AgentPanel>,
    theme: &gpui_kit::component::Theme,
) -> AnyElement {
    const COLLAPSE_AT: usize = 3;
    let is_local = machine.is_none();
    if paths.len() >= COLLAPSE_AT {
        let first_name = paths[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| paths[0].display().to_string());
        let title = tf(
            "{name} ({count} files)",
            &[("name", first_name), ("count", paths.len().to_string())],
        );
        let target_dir = common_parent_dir(paths, workspace);
        let subtitle = directory_card_subtitle(&target_dir, workspace, is_local);
        let open_dir = target_dir.clone();
        let card_machine = machine;
        let card_panel = panel;

        return div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(layout::SPACE_2)
            .child(
                div()
                    .id((id_prefix, ix * 64))
                    .min_w(px(210.))
                    .max_w(px(360.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .cursor_pointer()
                    .hover(|this| this.bg(theme.list_hover).border_color(theme.foreground.opacity(0.2)))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .on_click(move |_, _, cx| {
                        let _ = card_panel.update(cx, |_, cx| {
                            cx.emit(AgentPanelEvent::OpenDirectory {
                                machine: card_machine.clone(),
                                path: open_dir.clone(),
                            });
                        });
                    })
                    .child(
                        div()
                            .size(px(32.))
                            .flex_none()
                            .rounded(px(8.))
                            .bg(theme.secondary)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::FolderOpen)
                                    .size(ICON)
                                    .text_color(theme.foreground.opacity(0.8)),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(TEXT)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .when(!subtitle.is_empty(), |this| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(theme.muted_foreground)
                                        .child(subtitle),
                                )
                            }),
                    )
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(ICON)
                            .flex_none()
                            .text_color(theme.muted_foreground.opacity(0.7)),
                    ),
            )
            .into_any_element();
    }

    let reveal_tooltip = crate::surfaces::preview::reveal_label();
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap(layout::SPACE_2)
        .children(paths.iter().enumerate().map(|(n, path)| {
            let open_path = path.clone();
            let reveal_path = path.clone();
            let card_machine = machine.clone();
            let card_panel = panel.clone();
            let kind = crate::surfaces::preview::FileKind::from_path(path);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| path.display().to_string());
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_uppercase());
            let size = is_local
                .then(|| std::fs::metadata(path).ok().map(|m| crate::surfaces::preview::format_bytes(m.len())))
                .flatten();
            let rel_dir = workspace
                .and_then(|root| path.strip_prefix(root).ok())
                .and_then(|rel| rel.parent())
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.display().to_string());
            let mut meta_parts = Vec::new();
            if let Some(ext) = ext {
                meta_parts.push(ext);
            }
            if let Some(size) = size {
                meta_parts.push(size);
            } else if let Some(dir) = rel_dir {
                meta_parts.push(dir);
            }
            let subtitle = meta_parts.join(" · ");
            let card_group = SharedString::from(format!("{id_prefix}-g-{ix}-{n}"));

            div()
                .id((id_prefix, ix * 64 + n))
                .group(card_group.clone())
                .min_w(px(210.))
                .max_w(px(320.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(12.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .cursor_pointer()
                .hover(|this| this.bg(theme.list_hover).border_color(theme.foreground.opacity(0.2)))
                .flex()
                .items_center()
                .gap(px(10.))
                .on_click(move |_, _, cx| {
                    let _ = card_panel.update(cx, |_, cx| {
                        cx.emit(AgentPanelEvent::OpenFile {
                            machine: card_machine.clone(),
                            path: open_path.clone(),
                        });
                    });
                })
                .child(
                    div()
                        .size(px(32.))
                        .flex_none()
                        .rounded(px(8.))
                        .bg(theme.secondary)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(kind.icon()).size(ICON).text_color(theme.foreground.opacity(0.8))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(TEXT)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(name),
                        )
                        .when(!subtitle.is_empty(), |this| {
                            this.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(subtitle),
                            )
                        }),
                )
                .when(is_local, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .opacity(0.75)
                            .group_hover(card_group, |el| el.opacity(1.0))
                            .child(
                                Button::new(("file-card-reveal", ix * 64 + n))
                                    .ghost()
                                    .xsmall()
                                    .text_color(theme.muted_foreground)
                                    .app_icon(IconName::FolderOpen)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        cx.reveal_path(&reveal_path);
                                    })
                                    .app_tooltip(reveal_tooltip),
                            ),
                    )
                })
        }))
        .into_any_element()
}

/// One rendered attachment where the local pixel source (`display`, e.g. a
/// cached copy of a remote image) may differ from the logical file `target`
/// opened in the Preview surface when clicked.
#[derive(Clone, Debug)]
pub(super) struct AttachmentItem {
    pub display: PathBuf,
    pub target: PathBuf,
}

impl AttachmentItem {
    pub(super) fn same(path: PathBuf) -> Self {
        Self {
            display: path.clone(),
            target: path,
        }
    }
}

/// Render image and file attachments for a message:
/// - Single image: natural aspect ratio fitted inside `max_single`, rounded,
///   no border and no inner padding.
/// - Multiple images: uniform tiled grid (`ObjectFit::Cover`), rounded, no
///   border and no inner padding.
/// - Non-image files (and remote images still loading): compact file pills.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_attachment_items(
    id_prefix: &'static str,
    ix: usize,
    items: &[AttachmentItem],
    align_end: bool,
    max_single: (f32, f32),
    machine: Option<String>,
    panel: WeakEntity<AgentPanel>,
    theme: &gpui_kit::component::Theme,
) -> AnyElement {
    let images: Vec<(usize, &AttachmentItem)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| is_image_path(&item.display))
        .collect();
    let files: Vec<(usize, &AttachmentItem)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| !is_image_path(&item.display))
        .collect();

    let image_block: Option<AnyElement> = match images.as_slice() {
        [] => None,
        [(n, item)] => {
            let open_path = item.target.clone();
            let panel = panel.clone();
            let machine = machine.clone();
            let dims = cached_image_dimensions(&item.display);
            let (w, h, fit) = match dims {
                Some(d) => {
                    let (rw, rh) = fit_image_dimensions(d, max_single.0, max_single.1);
                    (px(rw), px(rh), ObjectFit::Cover)
                }
                None => (px(max_single.0.min(240.)), px(max_single.1.min(180.)), ObjectFit::Contain),
            };
            Some(
                div()
                    .id((id_prefix, ix * 64 + *n))
                    .w(w)
                    .h(h)
                    .flex_none()
                    .rounded(px(12.))
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(img(item.display.clone()).size_full().object_fit(fit))
                    .on_click(move |_, _, cx| {
                        let _ = panel.update(cx, |_, cx| {
                            cx.emit(AgentPanelEvent::OpenFile {
                                machine: machine.clone(),
                                path: open_path.clone(),
                            });
                        });
                    })
                    .context_menu(copy_image_menu(item.display.clone()))
                    .into_any_element(),
            )
        }
        many => {
            const GAP: f32 = 6.;
            let (cols, tile) = if many.len() == 2 || many.len() == 4 { (2, 160.) } else { (3, 132.) };
            let grid_max_w = px(cols as f32 * tile + (cols - 1) as f32 * GAP);
            Some(
                div()
                    .max_w(grid_max_w)
                    .flex()
                    .flex_wrap()
                    .when(align_end, |this| this.justify_end())
                    .gap(px(GAP))
                    .children(many.iter().map(|(n, item)| {
                        let open_path = item.target.clone();
                        let panel = panel.clone();
                        let machine = machine.clone();
                        div()
                            .id((id_prefix, ix * 64 + *n))
                            .size(px(tile))
                            .flex_none()
                            .rounded(px(10.))
                            .overflow_hidden()
                            .cursor_pointer()
                            .child(img(item.display.clone()).size_full().object_fit(ObjectFit::Cover))
                            .on_click(move |_, _, cx| {
                                let _ = panel.update(cx, |_, cx| {
                                    cx.emit(AgentPanelEvent::OpenFile {
                                        machine: machine.clone(),
                                        path: open_path.clone(),
                                    });
                                });
                            })
                            .context_menu(copy_image_menu(item.display.clone()))
                    }))
                    .into_any_element(),
            )
        }
    };

    let file_block: Option<AnyElement> = (!files.is_empty()).then(|| {
        div()
            .flex()
            .flex_wrap()
            .when(align_end, |this| this.justify_end())
            .gap(layout::SPACE_2)
            .children(files.into_iter().map(|(n, item)| {
                let open_path = item.target.clone();
                let panel = panel.clone();
                let machine = machine.clone();
                div()
                    .id((id_prefix, ix * 64 + n))
                    .h(px(32.))
                    .max_w(px(260.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(layout::RADIUS)
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .cursor_pointer()
                    .child(file_label(&item.target, theme))
                    .on_click(move |_, _, cx| {
                        let _ = panel.update(cx, |_, cx| {
                            cx.emit(AgentPanelEvent::OpenFile {
                                machine: machine.clone(),
                                path: open_path.clone(),
                            });
                        });
                    })
            }))
            .into_any_element()
    });

    div()
        .max_w(relative(if align_end { 0.82 } else { 0.80 }))
        .flex()
        .flex_col()
        .when(align_end, |this| this.items_end())
        .when(!align_end, |this| this.items_start())
        .gap(layout::SPACE_2)
        .children(image_block)
        .children(file_block)
        .into_any_element()
}

/// An info mark under a finished turn: pointing at it shows the tokens the
/// turn took. Amber when the turn sent the conversation again instead of
/// reading it from the cache, which the tooltip explains.
pub(super) fn render_turn_usage(end: usize, usage: TurnUsage, miss: Option<(u64, CacheMiss)>, cx: &App) -> AnyElement {
    let theme = cx.theme().clone();
    let warn = miss.is_some();
    div()
        .id(("turn-usage", end))
        .size(layout::CONTROL)
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .when(warn, |this| this.text_color(theme.warning))
        .hover(|this| this.bg(theme.list_hover))
        .child(Icon::new(if warn { IconName::CircleAlert } else { IconName::Info }).size(ICON))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::element(move |_, cx: &mut App| {
                let theme = cx.theme().clone();
                let row = |label: String, value: String| {
                    div()
                        .flex()
                        .justify_between()
                        .gap(layout::SPACE_4)
                        .child(div().text_color(theme.muted_foreground).child(label))
                        .child(value)
                };
                let sub_row = |label: String, value: String| {
                    div()
                        .pl(layout::SPACE_3)
                        .flex()
                        .justify_between()
                        .gap(layout::SPACE_4)
                        .text_color(theme.muted_foreground)
                        .child(label)
                        .child(value)
                };
                let total_input = usage.total_input();
                let cache_write = usage.cache_write.unwrap_or(0);
                let has_cache_breakdown = usage.cache_read > 0 || cache_write > 0;
                let cache_read_value = match usage.hit_rate() {
                    Some(rate) => format!("{} ({:.0}%)", format_tokens(usage.cache_read), rate * 100.),
                    None => format_tokens(usage.cache_read),
                };
                let has_meta = usage.requests.is_some() || usage.context.is_some();
                div()
                    .max_w(px(300.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .text_size(TEXT)
                    .child(row(t("Input").into(), format_tokens(total_input)))
                    .when(has_cache_breakdown && usage.input > 0, |this| {
                        this.child(sub_row(t("Uncached").into(), format_tokens(usage.input)))
                    })
                    .when(usage.cache_read > 0, |this| {
                        this.child(sub_row(t("Cache read").into(), cache_read_value))
                    })
                    .when(cache_write > 0, |this| {
                        this.child(sub_row(t("Cache write").into(), format_tokens(cache_write)))
                    })
                    .child(row(t("Output").into(), format_tokens(usage.output)))
                    .when(has_meta, |this| {
                        this.child(
                            div()
                                .mt(layout::SPACE_1)
                                .pt(layout::SPACE_1)
                                .border_t_1()
                                .border_color(theme.border)
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .when_some(usage.requests, |this, n| {
                                    this.child(row(t("Requests").into(), n.to_string()))
                                })
                                .when_some(usage.context, |this, tokens| {
                                    this.child(row(t("Current context").into(), format_tokens(tokens)))
                                }),
                        )
                    })
                    .when_some(miss, |this, (sent, why)| {
                        this.child(
                            div()
                                .mt(layout::SPACE_1)
                                .pt(layout::SPACE_1)
                                .border_t_1()
                                .border_color(theme.border)
                                .text_color(theme.warning)
                                .child(cache_miss_text(sent, why)),
                        )
                    })
            })
            .build(window, cx)
        })
        .into_any_element()
}

/// Split a transcript into turns at each user message.
pub(super) fn split_turns(items: &[ChatItem]) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    let mut body: Vec<usize> = Vec::new();
    let mut user: Option<usize> = None;
    let close = |user: Option<usize>, body: &mut Vec<usize>, turns: &mut Vec<Turn>| {
        if user.is_none() && body.is_empty() {
            return;
        }
        turns.push(Turn::from_body(items, user, body));
        body.clear();
    };
    for (ix, item) in items.iter().enumerate() {
        if matches!(item, ChatItem::User(_)) {
            close(user, &mut body, &mut turns);
            user = Some(ix);
        } else {
            body.push(ix);
        }
    }
    close(user, &mut body, &mut turns);
    turns
}

/// "Worked for 6m 21s".
pub(super) fn worked_for(ms: Option<u64>) -> String {
    let Some(ms) = ms else { return t("Worked").into() };
    let secs = (ms + 500) / 1000;
    match secs {
        0 => tf("Worked for {s}s", &[("s", "1".into())]),
        1..60 => tf("Worked for {s}s", &[("s", secs.to_string())]),
        60..3600 => tf("Worked for {m}m {s}s", &[("m", (secs / 60).to_string()), ("s", (secs % 60).to_string())]),
        _ => tf("Worked for {h}h {m}m", &[("h", (secs / 3600).to_string()), ("m", (secs % 3600 / 60).to_string())]),
    }
}

/// Normalize legacy or raw ACP tool titles (such as `File src/foo.rs` or raw
/// shell commands saved before structured parsing) into canonical tool kinds.
pub(super) fn canonical_tool<'a>(title: &'a str, detail: Option<&'a str>) -> (&'a str, Option<&'a str>) {
    if detail.is_none() {
        if let Some(rest) = title
            .strip_prefix("File ")
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('\n'))
        {
            if is_image_path(std::path::Path::new(rest)) {
                return ("View image", Some(rest));
            }
            return ("Read", Some(rest));
        }
        if crate::threads::looks_like_shell_command(title) {
            return ("Run", Some(title));
        }
    }
    (title, detail)
}

/// A tool call as one line of text, the way Codex reads: "Ran cargo test".
pub(super) fn tool_line(
    title: &str,
    detail: Option<&str>,
    running: bool,
    project: Option<&std::path::Path>,
) -> (IconName, String) {
    let (title, detail) = canonical_tool(title, detail);
    let detail = detail.map(|d| d.lines().next().unwrap_or("").trim()).unwrap_or("");
    // Paths inside the project read better relative to it; pasted images in
    // `.codey/images/` read better as their filename than `../../.codey/...`.
    let short = if title == "View image" && detail.contains(".codey/images/") {
        std::path::Path::new(detail)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| detail.to_string())
    } else {
        project
            .and_then(|root| std::path::Path::new(detail).strip_prefix(root).ok())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| detail.to_string())
    };
    // Each verb has its own key with and without the detail, so every
    // language places the detail where it reads naturally.
    let with = |(alone, with_detail): (&'static str, &'static str), rest: &str| {
        if rest.is_empty() { t(alone).to_string() } else { tf(with_detail, &[("detail", rest.to_string())]) }
    };
    let pick = |running_pair, done_pair| if running { running_pair } else { done_pair };
    match title {
        "Run" => (IconName::SquareTerminal, with(pick(("Running", "Running {detail}"), ("Ran", "Ran {detail}")), &short)),
        "Edit" => (IconName::FilePen, with(pick(("Editing", "Editing {detail}"), ("Edited", "Edited {detail}")), &short)),
        "Read" => (IconName::FileText, with(pick(("Reading", "Reading {detail}"), ("Read", "Read {detail}")), &short)),
        "Search" => (
            IconName::Search,
            with(pick(("Searching for", "Searching for {detail}"), ("Searched for", "Searched for {detail}")), &short),
        ),
        "Web" if detail.starts_with("http") => {
            (IconName::Globe, with(pick(("Fetching", "Fetching {detail}"), ("Fetched", "Fetched {detail}")), detail))
        }
        "Web" => (
            IconName::Globe,
            with(
                pick(
                    ("Searching the web for", "Searching the web for {detail}"),
                    ("Searched the web for", "Searched the web for {detail}"),
                ),
                detail,
            ),
        ),
        "Computer" if detail.is_empty() => (IconName::Monitor, t("Used the computer").into()),
        "Browser" if detail.is_empty() => (IconName::Globe, t("Used the browser").into()),
        "Computer" => (IconName::Monitor, detail.to_string()),
        "Browser" => (IconName::Globe, detail.to_string()),
        "Update todos" => (IconName::ListTodo, t("Updated todos").into()),
        "Generate image" => (IconName::Image, t(if running { "Generating image" } else { "Generated image" }).into()),
        "View image" => (IconName::Image, with(pick(("Viewing", "Viewing {detail}"), ("Viewed", "Viewed {detail}")), &short)),
        // A tool we do not know by name: its own name, untranslated.
        other => {
            let label = tool_title_preview(other);
            let text = if detail.is_empty() { label } else { format!("{label} {detail}") };
            (IconName::Wrench, text)
        }
    }
}

pub(super) fn tool_title_preview(title: &str) -> String {
    title.lines().next().unwrap_or_default().trim().to_owned()
}

pub(super) fn clean_thinking_line(line: &str) -> String {
    let mut s = line.trim();
    if s.starts_with('#') {
        s = s.trim_start_matches('#').trim();
    }
    if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")).or_else(|| s.strip_prefix("> ")) {
        s = rest.trim();
    }
    if let Some(rest) = s.strip_prefix("**").and_then(|r| r.strip_suffix("**")) {
        s = rest.trim();
    }
    s.chars().take(120).collect()
}

pub(super) fn latest_thinking_heading(text: &str) -> Option<String> {
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("**").and_then(|s| s.strip_suffix("**")) {
            let inner = rest.trim().trim_end_matches([':', '：']);
            if !inner.is_empty() && inner.chars().count() <= 56 {
                return Some(inner.to_string());
            }
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            let heading = trimmed[hashes + 1..].trim();
            if !heading.is_empty() && heading.chars().count() <= 56 {
                return Some(heading.to_string());
            }
        }
    }
    None
}

/// Concise preview for a `ChatItem::Thinking` row: while streaming, tracks the
/// latest heading or line so ongoing reasoning visibly advances; once settled,
/// shows the first non-empty line.
pub(super) fn thinking_preview(text: &str, streaming: bool) -> String {
    if streaming {
        if let Some(heading) = latest_thinking_heading(text) {
            return heading;
        }
        if let Some(last) = text.lines().rev().map(clean_thinking_line).find(|l| !l.is_empty()) {
            return last;
        }
    }
    text.lines()
        .map(clean_thinking_line)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
}

pub(super) fn clip_status(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

/// Dynamic status text for the live shimmer line at the bottom of a running turn.
pub(super) fn live_turn_status(items: &[ChatItem], turn: Option<&Turn>, project: Option<&std::path::Path>) -> String {
    let Some(turn) = turn.filter(|t| t.end.is_none()) else {
        return t("Working…").into();
    };
    let start = turn.user.map_or(0, |u| u + 1).min(items.len());
    let slice = &items[start..];

    // 1. Any currently running tool call takes priority.
    if let Some((title, detail)) = slice.iter().rev().find_map(|item| match item {
        ChatItem::Tool { title, detail, status: ToolStatus::Running, .. } => {
            Some((title.as_str(), detail.as_deref()))
        }
        _ => None,
    }) {
        let (_, line) = tool_line(title, detail, true, project);
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return clip_status(trimmed, 68);
        }
    }

    // 2. Otherwise inspect the latest item in the active turn.
    for item in slice.iter().rev() {
        match item {
            ChatItem::Assistant(text) if !without_control_lines(text).trim().is_empty() => {
                return t("Replying…").into();
            }
            ChatItem::Thinking(text) => {
                if let Some(heading) = latest_thinking_heading(text) {
                    return clip_status(&format!("{} · {heading}", t("Thought")), 68);
                }
                return t("Thinking…").into();
            }
            ChatItem::Plan(entries) => {
                if let Some(step) = entries
                    .iter()
                    .find(|e| matches!(e.status.as_str(), "in_progress" | "running" | "active"))
                    .map(|e| e.content.trim())
                    .filter(|s| !s.is_empty())
                {
                    return clip_status(step, 68);
                }
            }
            ChatItem::Tool { .. } => {
                if let Some(step) = slice.iter().rev().find_map(|i| match i {
                    ChatItem::Plan(entries) => entries
                        .iter()
                        .find(|e| matches!(e.status.as_str(), "in_progress" | "running" | "active"))
                        .map(|e| e.content.trim())
                        .filter(|s| !s.is_empty()),
                    _ => None,
                }) {
                    return clip_status(step, 68);
                }
                return t("Analyzing results…").into();
            }
            _ => {}
        }
    }

    t("Working…").into()
}

/// "Read files, ran commands, searched the web", the failures, and an icon.
pub(super) fn summarize_group(items: &[ChatItem], ixs: &[usize]) -> (String, usize, IconName) {
    // Each kind of tool, in order of first use, with how many times it ran.
    let mut kinds: Vec<(&str, usize)> = Vec::new();
    let mut failed = 0;
    for &ix in ixs {
        if let ChatItem::Tool { title, detail, status, .. } = &items[ix] {
            let (kind, _) = canonical_tool(title, detail.as_deref());
            // Commands exiting non-zero are routine; see `render_item`.
            if *status == ToolStatus::Failed && kind != "Run" {
                failed += 1;
            }
            match kinds.iter_mut().find(|(existing, _)| *existing == kind) {
                Some((_, count)) => *count += 1,
                None => kinds.push((kind, 1)),
            }
        }
    }
    let counted = |n: usize, one: &'static str, many: &'static str| {
        if n == 1 { t(one).to_string() } else { tf(many, &[("n", n.to_string())]) }
    };
    let mut parts: Vec<String> = Vec::new();
    for &(kind, n) in &kinds {
        let part = match kind {
            "Run" => counted(n, "ran 1 command", "ran {n} commands"),
            "Edit" => counted(n, "edited 1 file", "edited {n} files"),
            "Read" => counted(n, "read 1 file", "read {n} files"),
            "Search" => counted(n, "searched 1 time", "searched {n} times"),
            "Generate image" => counted(n, "generated 1 image", "generated {n} images"),
            "View image" => counted(n, "viewed 1 image", "viewed {n} images"),
            "Web" => t("searched the web").to_string(),
            "Computer" => t("used the computer").to_string(),
            "Browser" => t("used the browser").to_string(),
            "Update todos" => t("updated todos").to_string(),
            other => tool_title_preview(other),
        };
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    let kinds: Vec<&str> = kinds.iter().map(|(kind, _)| *kind).collect();
    let icon = match kinds.first().copied() {
        Some("Computer") => IconName::Monitor,
        Some("Browser") | Some("Web") => IconName::Globe,
        Some("Edit") => IconName::FilePen,
        Some("Read") => IconName::FileText,
        Some("View image") | Some("Generate image") => IconName::Image,
        Some("Run") => IconName::SquareTerminal,
        _ => IconName::Search,
    };
    (capitalize(&parts.join(t(", "))), failed, icon)
}


/// Keep only files from a list of dropped paths (directories are not attachable).
pub(super) fn droppable_attachment_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths.iter().filter(|path| path.is_file()).cloned().collect()
}

/// Whether a drop payload contains at least one attachable file.
pub(super) fn can_drop_composer_attachment(drag: &dyn std::any::Any) -> bool {
    drag.is::<DraggedFile>()
        || drag
            .downcast_ref::<ExternalPaths>()
            .is_some_and(|paths| paths.paths().iter().any(|path| path.is_file()))
}

/// Decide whether the bot composer stays in its single-line pill or expands
/// into a multi-line card with the toolbar underneath.
pub(super) fn next_bot_composer_expanded(
    currently_expanded: bool,
    text: &str,
    has_attachments: bool,
    wrap_rows: usize,
    fits_single_line: bool,
) -> bool {
    if has_attachments || text.contains('\n') || wrap_rows > 1 {
        return true;
    }
    if text.is_empty() {
        return false;
    }
    if currently_expanded {
        !fits_single_line
    } else {
        false
    }
}

/// Spinner plus "Working", in place of a running thread's timestamp.
/// Where a thread stands, as its sidebar dot shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ThreadStatus {
    /// The agent is working: green, pulsing.
    Working,
    /// The agent waits on an approval: amber.
    NeedsYou,
    /// The last turn ended in an error: red.
    Failed,
    /// A turn finished while the thread was not shown: blue.
    Done,
    /// Nothing new: grey.
    Idle,
}


pub(super) fn render_status_dot(status: ThreadStatus, id: u64, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let color = match status {
        ThreadStatus::Working => theme.success,
        ThreadStatus::NeedsYou => theme.warning,
        ThreadStatus::Failed => theme.danger,
        ThreadStatus::Done => theme.primary,
        ThreadStatus::Idle => theme.muted_foreground.opacity(0.35),
    };
    let dot = div()
        .id(("thread-status", id))
        .size(px(7.))
        .rounded_full()
        .bg(color);
    if status == ThreadStatus::Working {
        dot.with_animation(
            ("thread-status-pulse", id),
            Animation::new(std::time::Duration::from_millis(1200)).repeat().with_easing(pulsating_between(0.35, 1.)),
            |dot, delta| dot.opacity(delta),
        )
        .into_any_element()
    } else {
        dot.into_any_element()
    }
}

/// A worktree as a picker shows it: its branch, without Codey's prefix.
pub(super) fn worktree_label(worktree: &Worktree) -> String {
    worktree.branch.strip_prefix("codey/").unwrap_or(&worktree.branch).to_string()
}

/// An answer without the control lines some agents print as text, such as
/// `[MODE_UPDATE] yolo` when their approval mode changes, keeping `<bubble/>`
/// markers intact for multi-bubble bot message rendering.
pub(super) fn without_control_lines_for_bubbles(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let mut text = Cow::Borrowed(text);
    if text.contains(crate::bots::REMEMBER_OPEN) || text.contains(crate::bots::REMEMBER_ME_OPEN) {
        text = Cow::Owned(crate::bots::take_memories(&text).0);
    }
    if text.contains(crate::bots::NEW_TOPIC) {
        text = Cow::Owned(crate::bots::take_new_topic(&text).0);
    }
    if text.to_ascii_lowercase().contains("<agc-plan") {
        text = Cow::Owned(agc_core::strip_plan_tags(&text));
    }
    const MARKERS: [&str; 1] = ["[MODE_UPDATE]"];
    let is_control = |line: &str| MARKERS.iter().any(|m| line.trim_start().starts_with(m));
    if !text.lines().any(is_control) {
        return text;
    }
    text.lines().filter(|line| !is_control(line)).collect::<Vec<_>>().join("\n").into()
}

/// An answer without any control tags or lines (including `<bubble/>`), for
/// plain Markdown views, copy-to-clipboard and sidebar previews.
pub(super) fn without_control_lines(text: &str) -> std::borrow::Cow<'_, str> {
    let text = without_control_lines_for_bubbles(text);
    if text.contains(crate::bots::BUBBLE_SPLIT) {
        std::borrow::Cow::Owned(crate::bots::strip_bubble_tags(&text))
    } else {
        text
    }
}

/// The first paragraph of a Markdown answer, as written, up to a length a
/// preview shows; `None` for an answer with no text.
pub(super) fn first_paragraph(text: &str) -> Option<String> {
    let paragraph = text
        .split("\n\n")
        .map(str::trim)
        .find(|p| !p.is_empty())?;
    Some(match paragraph.char_indices().nth(400) {
        Some((cut, _)) => format!("{}…", &paragraph[..cut]),
        None => paragraph.to_string(),
    })
}

/// In place of a thread's time while a background task of its agent runs
/// and no turn does.
pub(super) fn render_background(cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(layout::SPACE_1)
        .text_size(TEXT)
        .text_color(theme.muted_foreground)
        .child(Icon::new(IconName::SquareTerminal).size(ICON))
        .child(t("Background"))
        .into_any_element()
}

/// How long, as "1h 2m", "3m 4s" or "5s".
pub(super) fn format_span(ms: u64) -> String {
    let secs = ms / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

pub(super) fn render_working(cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(layout::SPACE_1)
        .text_size(TEXT)
        .text_color(theme.primary)
        .child(Spinner::new().with_size(crate::style::size::icon_pixels(cx)).color(theme.primary))
        .child(t("Working"))
        .into_any_element()
}

/// A thread's menu: its row's right-click, and the "…" its row shows on hover.
/// What a right click on a project offers.
pub(super) fn project_menu(
    panel: WeakEntity<AgentPanel>,
    project: PathBuf,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let (new_thread, editor, rename, remove) = (panel.clone(), panel.clone(), panel.clone(), panel.clone());
        let (thread_in, opened, renamed, removed) = (project.clone(), project.clone(), project.clone(), project.clone());
        menu.item(crate::style::menu_item(t("New Thread")).on_click(move |_, window, cx| {
            new_thread.update(cx, |this, cx| this.new_thread_in_project(Some(thread_in.clone()), window, cx)).ok();
        }))
        .item(crate::style::menu_item(t("Open in Editor")).on_click(move |_, _, cx| {
            editor.update(cx, |this, cx| cx.emit(AgentPanelEvent::OpenProjectInEditor {
                machine: this.machine.clone(),
                project: opened.clone(),
            })).ok();
        }))
        .item(crate::style::menu_item(t("Edit")).on_click(move |_, window, cx| {
            rename.update(cx, |this, cx| this.open_project_dialog(Some(renamed.clone()), window, cx)).ok();
        }))
        .separator()
        .item(crate::style::menu_item(t("Remove Project…")).on_click(move |_, window, cx| {
            remove.update(cx, |this, cx| this.confirm_remove_project(removed.clone(), window, cx)).ok();
        }))
    }
}

pub(super) fn thread_menu(
    panel: WeakEntity<AgentPanel>,
    id: u64,
    settled: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let (new_tab, settle, delete) = (panel.clone(), panel.clone(), panel.clone());
        menu.item(crate::style::menu_item(t("Open in New Tab")).on_click(move |_, window, cx| {
            new_tab.update(cx, |this, cx| this.open_in_new_tab(id, window, cx)).ok();
        }))
        .separator()
        .item(
            crate::style::menu_item(t(if settled { "Unarchive" } else { "Archive" })).on_click(move |_, _, cx| {
                settle.update(cx, |this, cx| this.set_settled(id, !settled, cx)).ok();
            }),
        )
        .separator()
        .item(crate::style::menu_item(t("Delete…")).on_click(move |_, window, cx| {
            delete.update(cx, |this, cx| this.confirm_delete(id, window, cx)).ok();
        }))
    }
}

/// An attached file that is not an image: its icon and name.
pub(super) fn file_label(path: &std::path::Path, theme: &gpui_kit::component::Theme) -> Div {
    let name = attachment_name(path);
    div()
        .h_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap(layout::SPACE_2)
        .text_size(TEXT)
        .text_color(theme.foreground)
        .child(Icon::new(IconName::FileText).size(ICON).flex_none().text_color(theme.muted_foreground))
        .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name))
}

/// A file's name, short: a name that holds a path (a `:` in it is a `/` in
/// Finder, "/Users/…/BIR_FORM_USA.docx") shows its last part, and a long one
/// is shortened in the middle so its end and extension still show.
pub(super) fn attachment_name(path: &std::path::Path) -> String {
    const HEAD: usize = 8;
    const TAIL: usize = 18;
    let full = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = full.rsplit(':').find(|part| !part.is_empty()).unwrap_or(&full).to_string();
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= HEAD + TAIL + 1 {
        return name;
    }
    let head: String = chars[..HEAD].iter().collect();
    let tail: String = chars[chars.len() - TAIL..].iter().collect();
    format!("{head}…{tail}")
}
