//! Agent conversations, persisted as one JSON file in Application Support.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use agl::protocol::{AgentEvent, ToolImage};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::Db;
use crate::i18n::{t, tf};

/// agl's access levels, with the names shown in the UI.
pub const ACCESS_READ_ONLY: &str = "read_only";
pub const ACCESS_LEVELS: [(&str, &str); 4] = [
    ("full", "Full access"),
    ("edit", "Auto edit"),
    ("ask", "Ask first"),
    (ACCESS_READ_ONLY, "Read only"),
];

/// Whether an access mode forbids Codey mutations made on behalf of a
/// thread. The persisted representation remains a string for compatibility
/// with older thread records and remote devices.
pub fn access_is_read_only(access: &str) -> bool {
    access == ACCESS_READ_ONLY
}

/// An access level's name in the current language.
pub fn access_name(access: &str) -> &'static str {
    t(ACCESS_LEVELS
        .iter()
        .find(|(id, _)| *id == access)
        .map(|(_, name)| *name)
        .unwrap_or("Full access"))
}

/// A thread's title for display. The titles Codey gives threads itself are
/// stored in English and shown in the current language.
pub fn display_title(title: &str) -> String {
    match title {
        "New thread" => t("New thread").into(),
        "Image" => t("Image").into(),
        other => other.to_string(),
    }
}

/// A display name for an agl agent id, for when detection has not run.
pub fn agent_name(id: &str) -> String {
    match id {
        "claude" => "Claude Code".into(),
        "codex" => "Codex".into(),
        "gemini" => "Gemini CLI".into(),
        "antigravity" => "Antigravity".into(),
        "kiro" => "Kiro CLI".into(),
        "opencode" => "OpenCode".into(),
        "cursor" => "Cursor Agent".into(),
        "kimi" => "Kimi Code".into(),
        "grok" => "Grok Build".into(),
        other => other.into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: String,
}

/// External IM channel metadata for a message that arrived from an IM bridge
/// (e.g. WeChat or Telegram via `imc` sidecar).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImSource {
    /// Channel slug: `"wechat"`, `"telegram"`, etc.
    pub channel: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sender_name: String,
}

impl ImSource {
    pub fn channel_label(&self) -> String {
        match self.channel.as_str() {
            "wechat" => "WeChat".into(),
            "telegram" => "Telegram".into(),
            "feishu" => "Feishu".into(),
            "slack" => "Slack".into(),
            "discord" => "Discord".into(),
            other => other.to_string(),
        }
    }
}

/// What the user sent: text, and the files attached to it (`images`: pasted
/// images at first, any file since; the name stays for saved threads).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<PathBuf>,
    /// The scheduled task that sent it, by id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// It starts a new session of the thread: the agent does not remember
    /// what came before it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh: bool,
    /// Source device ID for paths in `images` that originated on a remote
    /// device (e.g. dragged from a remote file tree). Consumed when dispatching
    /// so files already on the target device are passed straight through.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub attachment_machines: std::collections::HashMap<PathBuf, String>,
    /// Compact the conversation (`/compact`) immediately before sending this
    /// message; consumed atomically by the engine on enqueue.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact_first: bool,
    /// Present when this message originated from an external IM channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub im_source: Option<ImSource>,
}

impl From<String> for UserMessage {
    fn from(text: String) -> Self {
        Self { text, ..Default::default() }
    }
}

impl From<&str> for UserMessage {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl UserMessage {
    /// The prompt for the agent: the text, then where to find each image.
    /// agl prompts are text only, so the agent reads the images from disk.
    pub fn prompt(&self) -> String {
        let mut prompt = self.text.clone();
        if !self.images.is_empty() {
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            let all_images = self.images.iter().all(|p| is_image_path(p));
            prompt.push_str(match (all_images, self.images.len() == 1) {
                (true, true) => "The user attached an image. Open it with your image-viewing or file-reading tool:",
                (true, false) => "The user attached images. Open them with your image-viewing or file-reading tool:",
                (false, true) => "The user attached a file. Open it with your file-reading tool:",
                (false, false) => "The user attached files. Open them with your file-reading tool:",
            });
            for path in &self.images {
                prompt.push_str(&format!("\n- {}", path.display()));
            }
        }
        prompt
    }

    /// The message behind a prompt another device (or window) sent into a
    /// shared session: without the device briefing and handoff transcript
    /// Codey prepends, and with the attachment list it appends taken back
    /// out into `images`.
    pub fn from_prompt(prompt: &str) -> Self {
        let mut text = prompt;
        for (start, end) in [("<codey-devices>", "</codey-devices>\n\n"), ("Context handoff:", "</transcript>\n\n")] {
            if text.starts_with(start)
                && let Some(at) = text.find(end)
            {
                text = &text[at + end.len()..];
            }
        }
        const LEADS: [&str; 4] = [
            "The user attached an image. Open it with your image-viewing or file-reading tool:",
            "The user attached images. Open them with your image-viewing or file-reading tool:",
            "The user attached a file. Open it with your file-reading tool:",
            "The user attached files. Open them with your file-reading tool:",
        ];
        for lead in LEADS {
            let at = if text.starts_with(lead) {
                Some(0)
            } else {
                text.rfind(&format!("\n\n{lead}")).map(|at| at + 2)
            };
            let Some(at) = at else { continue };
            let list = &text[at + lead.len()..];
            let images: Option<Vec<PathBuf>> = list
                .strip_prefix("\n- ")
                .map(|rest| rest.split("\n- ").map(PathBuf::from).collect());
            if let Some(images) = images.filter(|paths| paths.iter().all(|p| !p.as_os_str().is_empty())) {
                return Self { text: text[..at.saturating_sub(2)].to_string(), images, ..Default::default() };
            }
        }
        text.into()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ChatItem {
    User(UserMessage),
    Assistant(String),
    Thinking(String),
    Tool {
        id: String,
        title: String,
        detail: Option<String>,
        path: Option<PathBuf>,
        output: Option<String>,
        status: ToolStatus,
        /// Code the tool ran (Codex computer/browser use).
        #[serde(default)]
        code: Option<String>,
        /// Images the tool returned, saved under Application Support.
        #[serde(default)]
        images: Vec<PathBuf>,
    },
    Approval {
        request_id: String,
        title: String,
        detail: Option<String>,
        options: Vec<String>,
        /// allow | allow_session | deny, once answered.
        decision: Option<String>,
    },
    /// Native structured question asked by an agent (Claude `AskUserQuestion`,
    /// Codex `item/tool/requestUserInput`, etc.).
    Question {
        request_id: String,
        questions: Vec<agl::protocol::QuestionItem>,
        /// Map of question id/prompt -> selected labels or custom reply.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answers: Option<HashMap<String, Vec<String>>>,
        /// `client` | `timeout` | `cancelled`, once resolved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_by: Option<String>,
    },
    Plan(Vec<PlanEntry>),
    /// The end of a turn: how long the agent worked, and when (unix secs).
    TurnEnd {
        ms: Option<u64>,
        #[serde(default)]
        at: Option<u64>,
        /// The tokens the turn took, when its agent says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TurnUsage>,
    },
    /// The thread moved to another agent or model.
    Handoff {
        from_agent: String,
        from_label: String,
        to_agent: String,
        to_label: String,
    },
    Error(String),
}


mod worktree;
mod tools;
mod store;
#[cfg(test)]
mod tests;

pub use worktree::*;
pub use tools::*;
pub use store::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Thread {
    pub id: u64,
    /// Stable identity for replaying a create after a lost acknowledgement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_key: Option<String>,
    pub title: String,
    /// The folder the agent works in, on `machine`.
    pub project: Option<PathBuf>,
    /// The nex device the agent runs on; `None` is this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// That device's name when the thread started, for while it is offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_name: Option<String>,
    /// The workspace it belongs to; `None`: its device's first workspace
    /// (threads from before workspaces).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub agent: String,
    pub access: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Each agent's own conversation id, to resume it in a fresh agl session.
    #[serde(default)]
    pub native_ids: HashMap<String, String>,
    /// The prompt that reset this thread. Its agents open new SDK sessions
    /// without disturbing any others that still have background work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_epoch: Option<String>,
    /// How many items each agent has seen; a handoff sends it the rest.
    #[serde(default)]
    pub seen: HashMap<String, usize>,
    /// The worktree the agent works in instead of `project` itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    /// The starting branch for a new worktree or a pending project checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_branch: Option<String>,
    /// Done with: kept, but listed apart.
    #[serde(default)]
    pub settled: bool,
    /// When the thread was archived (Unix seconds), for ordering and future cleanup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<u64>,
    /// Set when the user manually unarchives a thread so auto-archive will not
    /// immediately re-archive it; cleared on the next message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_archive_exempt: bool,
    /// The scheduled task that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// How large the agent's context was after its last turn, as it
    /// reported: what the next message sends again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
    /// The bot it is a chat with (or, with `member_of`, works for in a group).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<String>,
    /// A chat of bots, a group's or a bot's private one: it runs no agent
    /// itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<crate::bots::Chat>,
    /// The group chat whose bot `bot` works here, out of sight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_of: Option<u64>,
    pub items: Vec<ChatItem>,
    pub updated_at: u64,
}

/// The tokens in an agent's context window, and the window's size when known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    /// Prompt cache TTL in seconds as reported by the provider (e.g. Claude's
    /// 3600s for 1h ephemeral cache or 300s for 5m ephemeral cache).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl_secs: Option<u64>,
}

fn claude_cache_ttl_secs(usage: &serde_json::Value, last: &serde_json::Value) -> Option<u64> {
    let from = |node: &serde_json::Value| {
        let cc = &node["cache_creation"];
        if cc["ephemeral_1h_input_tokens"].as_u64().unwrap_or(0) > 0 {
            Some(60 * 60)
        } else if cc["ephemeral_5m_input_tokens"].as_u64().unwrap_or(0) > 0 {
            Some(5 * 60)
        } else {
            None
        }
    };
    from(last).or_else(|| from(&usage["usage"]))
}

impl ContextUsage {
    /// Read a turn's `usage` as agl passes it on. Claude Code sums the
    /// turn's requests in `usage` but keeps its last one in
    /// `usage.iterations`; Codex reports the last request in
    /// `last`; ACP agents report `used` and `size`.
    pub fn from_turn(usage: &serde_json::Value) -> Option<Self> {
        let n = |v: &serde_json::Value, key: &str| v[key].as_u64().unwrap_or(0);
        // Claude Code
        if let Some(last) = usage["usage"]["iterations"].as_array().and_then(|i| i.last()) {
            let tokens = n(last, "input_tokens")
                + n(last, "cache_read_input_tokens")
                + n(last, "cache_creation_input_tokens")
                + n(last, "output_tokens");
            let window = usage["model_usage"]
                .as_object()
                .and_then(|models| models.values().filter_map(|m| m["contextWindow"].as_u64()).max());
            let cache_ttl_secs = claude_cache_ttl_secs(usage, last);
            return (tokens > 0).then_some(Self { tokens, window, cache_ttl_secs });
        }
        // Codex: input already counts the cached part.
        if let Some(last) = usage.get("last").filter(|l| l.is_object()) {
            let tokens = last["totalTokens"]
                .as_u64()
                .unwrap_or_else(|| n(last, "inputTokens") + n(last, "outputTokens"));
            let window = usage["modelContextWindow"].as_u64();
            return (tokens > 0).then_some(Self { tokens, window, cache_ttl_secs: None });
        }
        // ACP `usage_update`
        if let Some(used) = usage["used"].as_u64() {
            return (used > 0).then_some(Self {
                tokens: used,
                window: usage["size"].as_u64(),
                cache_ttl_secs: None,
            });
        }
        None
    }
}

/// The tokens one turn took, as its agent reported them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    /// Input sent past the cache: paid in full.
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    /// Input read from the cache.
    #[serde(default)]
    pub cache_read: u64,
    /// Input written to the cache; `None` when the agent does not say (Codex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    /// The model requests the turn made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    /// The context after the turn: what the next one sends again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    /// Codex counts a whole session: its totals after this turn (input,
    /// cached, output), to tell the next turn's share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<[u64; 3]>,
}

impl TurnUsage {
    /// Read a turn's `usage` as agl passes it on; `previous` is the last
    /// turn's, for agents that count the whole session (Codex).
    pub fn from_turn(usage: &serde_json::Value, previous: Option<&TurnUsage>) -> Option<Self> {
        let n = |v: &serde_json::Value, key: &str| v[key].as_u64().unwrap_or(0);
        let context = ContextUsage::from_turn(usage).map(|c| c.tokens);
        // Claude Code: the turn's requests summed.
        let claude = &usage["usage"];
        if claude.is_object() {
            let turn = Self {
                input: n(claude, "input_tokens"),
                output: n(claude, "output_tokens"),
                cache_read: n(claude, "cache_read_input_tokens"),
                cache_write: Some(n(claude, "cache_creation_input_tokens")),
                requests: usage["num_turns"].as_u64(),
                context,
                session: None,
            };
            return (turn.total_input() + turn.output > 0).then_some(turn);
        }
        // Codex: the session so far; this turn is what it added.
        let total = &usage["total"];
        if total.is_object() {
            let now = [n(total, "inputTokens"), n(total, "cachedInputTokens"), n(total, "outputTokens")];
            let before = previous.and_then(|p| p.session).filter(|b| b.iter().zip(&now).all(|(b, n)| b <= n));
            let [input, cached, output] = match before {
                Some(b) => [now[0] - b[0], now[1] - b[1], now[2] - b[2]],
                // A new session (or the first turn) starts from nothing.
                None => now,
            };
            let turn = Self {
                input: input.saturating_sub(cached),
                output,
                cache_read: cached.min(input),
                cache_write: None,
                requests: None,
                context,
                session: Some(now),
            };
            return (input + output > 0).then_some(turn);
        }
        None
    }

    /// All the input the turn sent, cached or not.
    pub fn total_input(&self) -> u64 {
        self.input + self.cache_read + self.cache_write.unwrap_or(0)
    }

    /// The share of the input read from the cache.
    pub fn hit_rate(&self) -> Option<f64> {
        let total = self.total_input();
        (total > 0).then(|| self.cache_read as f64 / total as f64)
    }
}

/// Why a turn's agent could not use the cache the turn before left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheMiss {
    /// It expired: the turn started this long after the last one ended.
    Expired { idle: u64 },
    /// The thread moved to another agent or model.
    Switched,
    /// Some other reason (an eviction, a shorter cache, a compaction);
    /// `idle` as for `Expired`, when known.
    Missed { idle: Option<u64> },
}

/// A context smaller than this is cheap to send again: no warning.
const MISS_MIN_CONTEXT: u64 = 20_000;

/// Look back only as far as the last explicit reset of all native sessions.
fn since_fresh_prompt(items: &[ChatItem]) -> impl Iterator<Item = (usize, &ChatItem)> {
    items.iter().enumerate().rev().take_while(|(_, item)| !matches!(item, ChatItem::User(message) if message.fresh))
}

/// Whether the turn ending at item `end` sent the conversation again
/// instead of reading it from the cache; how much it sent, and why.
pub fn cache_miss(items: &[ChatItem], end: usize) -> Option<(u64, CacheMiss)> {
    let ChatItem::TurnEnd { ms, at, usage: Some(usage) } = items.get(end)? else { return None };
    // The turn before, and what it left in the context.
    let (before, prev_at, prev_context) = since_fresh_prompt(&items[..end]).find_map(|(ix, item)| match item {
        ChatItem::TurnEnd { at, usage, .. } => Some((ix, *at, usage.and_then(|u| u.context))),
        _ => None,
    })?;
    let prev_context = prev_context.filter(|c| *c >= MISS_MIN_CONTEXT)?;
    let sent = match usage.cache_write {
        // Claude: the context written to the cache again.
        Some(written) => (written * 10 >= prev_context * 6).then_some(written)?,
        // Codex: little of it read from the cache.
        None => (usage.cache_read * 10 < prev_context * 3).then_some(usage.input)?,
    };
    let switched = items[before..end].iter().any(|item| matches!(item, ChatItem::Handoff { .. }));
    let started = at.map(|at| at.saturating_sub(ms.unwrap_or(0) / 1000));
    let idle = prev_at.zip(started).map(|(prev, start)| start.saturating_sub(prev));
    let why = match idle {
        Some(idle) if idle >= CACHE_TTL_SECS => CacheMiss::Expired { idle },
        _ if switched => CacheMiss::Switched,
        idle => CacheMiss::Missed { idle },
    };
    Some((sent, why))
}

/// A token count in a few characters: 950, 12.5k, 222k, 1M.
pub fn format_tokens(n: u64) -> String {
    let short = |value: f64, unit: &str| {
        let text = if value < 10.0 { format!("{value:.1}") } else { format!("{value:.0}") };
        format!("{}{unit}", text.trim_end_matches(".0"))
    };
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => short(n as f64 / 1_000.0, "k"),
        _ => short(n as f64 / 1_000_000.0, "M"),
    }
}

/// After this long without a turn an agent's prompt cache has expired (Claude
/// Code keeps it for an hour on subscriptions, 5m on API keys), so the next
/// message pays for the whole context again.
pub const CACHE_TTL_SECS: u64 = 60 * 60;
/// Context size above which idle compaction applies (matches Claude Code / T3 Code 200k).
pub const LARGE_CONTEXT_TOKENS: u64 = 200_000;
/// How early before prompt cache expiry proactive background compaction runs.
pub const IDLE_COMPACTION_LEAD_SECS: u64 = 120;
/// Default number of inactive days before a sidebar thread auto-archives (matches T3 Code).
pub const DEFAULT_AUTO_ARCHIVE_DAYS: Option<u16> = Some(3);
/// Preset choices offered in Settings → General for auto-archiving inactive threads.
pub const AUTO_ARCHIVE_PRESETS: &[Option<u16>] = &[None, Some(3), Some(7), Some(14), Some(30)];

/// When to compact an idle Claude thread over 200k tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleCompaction {
    /// When returning to a thread whose prompt cache has expired, pre-select a
    /// Compact chip beside Send so the next message runs `/compact` first.
    #[default]
    OnReturn,
    /// Proactively run `/compact` ~2 minutes before the prompt cache expires,
    /// while the context is still warm in cache. Falls back to `OnReturn` if
    /// the cache already expired while the app was closed.
    BeforeCacheExpires,
    /// Never suggest or run automatic idle compaction.
    Off,
}

impl IdleCompaction {
    pub const ALL: [Self; 3] = [Self::OnReturn, Self::BeforeCacheExpires, Self::Off];

    pub fn label(self) -> &'static str {
        match self {
            Self::OnReturn => "When you return",
            Self::BeforeCacheExpires => "Before cache expires",
            Self::Off => "Never",
        }
    }
}

/// Transcripts handed to another agent keep at most this many characters.
const MAX_HANDOFF_CHARS: usize = 60_000;

impl Thread {
    pub fn new(project: Option<PathBuf>, agent: String, access: String) -> Self {
        // Integers up to 2^53-1 round-trip through phone/JS clients. Separate
        // CLI processes can now create threads in the same millisecond.
        let key = uuid::Uuid::new_v4();
        Self {
            id: key.as_u128() as u64 & ((1 << 53) - 1),
            creation_key: Some(key.to_string()),
            title: "New thread".into(),
            project,
            machine: None,
            machine_name: None,
            workspace: None,
            agent,
            access,
            model: None,
            effort: None,
            native_ids: HashMap::new(),
            session_epoch: None,
            seen: HashMap::new(),
            worktree: None,
            start_branch: None,
            settled: false,
            settled_at: None,
            auto_archive_exempt: false,
            task: None,
            context: None,
            bot: None,
            group: None,
            member_of: None,
            items: Vec::new(),
            updated_at: now_secs(),
        }
    }

    /// The folder of its own a thread with no project works in, under
    /// `threads`. A bot's thread works in its chat's instead
    /// ([`Thread::chat_workspace`]).
    pub fn own_dir(&self) -> PathBuf {
        crate::paths::thread_dir(self.id)
    }

    /// Where the bots of this chat (a bot's private chat, or a group chat)
    /// work: the folder chosen for it, else a workspace of its own, a
    /// private chat's in its bot's folder and a group's in the group's.
    pub fn chat_workspace(&self) -> Option<PathBuf> {
        let group = self.group.as_ref()?;
        Some(group.folder.clone().unwrap_or_else(|| match (&self.bot, &group.group) {
            (Some(bot), _) => crate::paths::bot_dir(bot).join("workspace"),
            (None, Some(id)) => crate::paths::group_dir(id).join("workspace"),
            // A group's chat from before groups had ids, not yet given one.
            (None, None) => crate::paths::thread_dir(self.id),
        }))
    }

    /// A bot's private chat, a group chat, or a bot's work in one: listed
    /// under Bots, apart from projects and chats, and kept on this device.
    pub fn is_bot_space(&self) -> bool {
        self.bot.is_some() || self.group.is_some() || self.member_of.is_some()
    }

    /// A bot's private chat: the one the user sees (a group of one, whose
    /// topics are hidden threads), or, before topics, a thread of its own.
    pub fn is_bot_chat(&self) -> bool {
        self.bot.is_some() && self.member_of.is_none()
    }

    /// A group chat of several bots.
    pub fn is_group_chat(&self) -> bool {
        self.group.is_some() && self.bot.is_none()
    }

    /// Whether the desktop can open this conversation. Member threads supply inline work.
    pub fn can_open_chat(&self) -> bool {
        self.member_of.is_none() && (cfg!(feature = "bot-groups") || !self.is_group_chat())
    }

    /// When the last turn ended, if one has.
    pub fn last_turn_at(&self) -> Option<u64> {
        self.items.iter().rev().find_map(|item| match item {
            ChatItem::TurnEnd { at, .. } => Some(*at),
            _ => None,
        })?
    }

    /// Most recent recorded activity timestamp (Unix seconds).
    pub fn last_activity_at(&self) -> u64 {
        self.updated_at.max(self.last_turn_at().unwrap_or(0))
    }

    /// Manually archive or unarchive this thread. Unarchiving marks it exempt
    /// from auto-archive until its next message so it is not immediately swept
    /// back into Archived.
    pub fn mark_settled(&mut self, settled: bool, now: u64) {
        self.settled = settled;
        self.settled_at = settled.then_some(now);
        self.auto_archive_exempt = !settled;
    }

    /// Bring an archived or exempt thread back into normal active lifecycle
    /// when a new message is sent; returns `true` if it was archived.
    pub fn resume_from_message(&mut self) -> bool {
        let was_settled = self.settled;
        self.settled = false;
        self.settled_at = None;
        self.auto_archive_exempt = false;
        was_settled
    }

    /// Whether the thread is waiting on an unanswered permission approval or question.
    pub fn has_pending_approval(&self) -> bool {
        self.items.iter().rev().any(|item| {
            matches!(
                item,
                ChatItem::Approval { decision: None, .. } | ChatItem::Question { resolved_by: None, .. }
            )
        })
    }

    /// Whether this thread's agent supports `/compact` idle compaction (Claude).
    pub fn supports_compaction(&self) -> bool {
        crate::agl_bridge::agent_protocol(&self.agent) == Some(agl::agents::Protocol::Claude)
            || self.agent == "claude"
    }

    /// Whether the latest user message in this thread was already `/compact`.
    pub fn last_user_was_compact(&self) -> bool {
        self.items
            .iter()
            .rev()
            .find_map(|item| match item {
                ChatItem::User(msg) => Some(msg.text.trim().eq_ignore_ascii_case("/compact")),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// Unix timestamp (seconds) when the current prompt cache expires.
    pub fn cache_expires_at(&self) -> Option<u64> {
        let context = self.context?;
        let ttl = context.cache_ttl_secs.unwrap_or(CACHE_TTL_SECS);
        Some(self.last_turn_at()?.saturating_add(ttl))
    }

    /// The context the next message would send uncached, when it is large:
    /// the agent last answered longer ago than its cache lasts.
    pub fn stale_large_context(&self, now: u64) -> Option<u64> {
        let context = self.context?;
        if context.tokens < LARGE_CONTEXT_TOKENS || self.last_user_was_compact() {
            return None;
        }
        (now >= self.cache_expires_at()?).then_some(context.tokens)
    }

    /// Whether a warm large Claude thread is inside its proactive compaction
    /// window (`[expires_at - IDLE_COMPACTION_LEAD_SECS, expires_at)`).
    pub fn idle_compaction_due(&self, now: u64) -> bool {
        if !self.supports_compaction() || self.last_user_was_compact() {
            return false;
        }
        let Some(context) = self.context else { return false };
        if context.tokens < LARGE_CONTEXT_TOKENS {
            return false;
        }
        let Some(expires_at) = self.cache_expires_at() else { return false };
        let start = expires_at.saturating_sub(IDLE_COMPACTION_LEAD_SECS);
        now >= start && now < expires_at
    }

    /// Where the agent works: its worktree, the project, or for a local thread without
    /// one, its own folder under `~/.codey/threads` (a bot's, its chat's
    /// workspace: `chat` is the chat it works for). A remote thread
    /// without a folder lets the remote agl pick.
    pub fn cwd(&self, chat: Option<&Thread>) -> Option<PathBuf> {
        if let Some(project) = &self.project {
            return Some(match &self.worktree {
                Some(worktree) if self.machine.is_none() => worktree.dir_for(project),
                Some(_) => return None, // The owning device resolves this path.
                None => project.clone(),
            });
        }
        if self.machine.is_some() {
            return None;
        }
        let dir = match chat.filter(|_| self.member_of.is_some()).and_then(Thread::chat_workspace) {
            Some(dir) => dir,
            None => self.own_dir(),
        };
        match std::fs::create_dir_all(&dir) {
            Ok(()) => Some(dir),
            Err(err) => {
                eprintln!("codey: cannot create {}: {err}", dir.display());
                None
            }
        }
    }

    /// Everything but the transcript, without copying it: what another
    /// device is told about the thread besides its items.
    pub fn meta_clone(&self) -> Thread {
        Thread {
            id: self.id,
            creation_key: self.creation_key.clone(),
            title: self.title.clone(),
            project: self.project.clone(),
            machine: self.machine.clone(),
            machine_name: self.machine_name.clone(),
            workspace: self.workspace.clone(),
            agent: self.agent.clone(),
            access: self.access.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            native_ids: self.native_ids.clone(),
            session_epoch: self.session_epoch.clone(),
            seen: self.seen.clone(),
            worktree: self.worktree.clone(),
            start_branch: self.start_branch.clone(),
            settled: self.settled,
            settled_at: self.settled_at,
            auto_archive_exempt: self.auto_archive_exempt,
            task: self.task.clone(),
            context: self.context,
            bot: self.bot.clone(),
            member_of: self.member_of,
            group: self.group.clone(),
            items: Vec::new(),
            updated_at: self.updated_at,
        }
    }

    pub fn session_name(&self, fresh_turn: Option<&str>) -> String {
        match fresh_turn.or(self.session_epoch.as_deref()) {
            Some(epoch) => format!("codey:{}:{}:{}", self.id, self.agent, epoch),
            None => format!("codey:{}:{}", self.id, self.agent),
        }
    }

    /// Switch to another agent or model, marking the point in the transcript.
    pub fn switch(&mut self, agent: String, model: Option<String>, from_label: String, to_label: String) {
        if agent == self.agent && model == self.model {
            return;
        }
        if !self.items.is_empty() {
            self.items.push(ChatItem::Handoff {
                from_agent: self.agent.clone(),
                from_label,
                to_agent: agent.clone(),
                to_label,
            });
        }
        if agent != self.agent {
            // Efforts are per model family; let the new agent use its default.
            self.effort = None;
            // The new agent's context is its own, unknown until it answers.
            self.context = None;
        }
        self.agent = agent;
        self.model = model;
    }

    /// The part of the conversation the current agent has not seen, as a
    /// transcript to prepend to its next prompt.
    pub fn handoff_context(&self) -> Option<String> {
        let seen = self.seen.get(&self.agent).copied().unwrap_or(0).min(self.items.len());
        let unseen = &self.items[seen..];
        let start = unseen.iter().rposition(|item| matches!(item, ChatItem::User(message) if message.fresh)).unwrap_or(0);
        let mut lines = Vec::new();
        for item in &unseen[start..] {
            match item {
                ChatItem::User(message) => lines.push(format!("User: {}", message.prompt())),
                ChatItem::Assistant(text) => lines.push(format!("Assistant: {text}")),
                ChatItem::Tool {
                    title,
                    detail,
                    status,
                    ..
                } => lines.push(format!(
                    "[tool {title}{}{}]",
                    detail.as_ref().map(|d| format!(": {}", d.lines().next().unwrap_or(""))).unwrap_or_default(),
                    if *status == ToolStatus::Failed { " (failed)" } else { "" }
                )),
                ChatItem::Handoff { to_label, .. } => lines.push(format!("[switched to {to_label}]")),
                _ => {}
            }
        }
        if !lines.iter().any(|l| l.starts_with("User:") || l.starts_with("Assistant:")) {
            return None;
        }
        let mut transcript = lines.join("\n\n");
        if transcript.len() > MAX_HANDOFF_CHARS {
            let mut cut = transcript.len() - MAX_HANDOFF_CHARS;
            while !transcript.is_char_boundary(cut) {
                cut += 1;
            }
            transcript = format!("…\n{}", &transcript[cut..]);
        }
        Some(format!(
            "Context handoff: this conversation was carried on with another coding agent. \
             Below is what happened since you last took part, for context; continue from it.\n\
             <transcript>\n{transcript}\n</transcript>\n\n"
        ))
    }

    /// Each agent resumes its own native conversation after a handoff. A
    /// model switch within that conversation keeps its cumulative counters.
    fn previous_session_usage(&self) -> Option<&TurnUsage> {
        let mut agent = self.agent.as_str();
        since_fresh_prompt(&self.items).find_map(|(_, item)| match item {
            ChatItem::Handoff { from_agent, .. } => {
                agent = from_agent;
                None
            }
            ChatItem::TurnEnd { usage: Some(u), .. } if agent == self.agent && u.session.is_some() => Some(u),
            _ => None,
        })
    }

    /// Fold one agl event into the transcript.
    pub fn apply(&mut self, event: AgentEvent) {
        self.updated_at = now_secs();
        match event {
            // Codey adds the user's message itself, without the handoff context.
            AgentEvent::UserMessage { .. } => {}
            AgentEvent::TextDelta { text, .. } => match self.items.last_mut() {
                Some(ChatItem::Assistant(existing)) => existing.push_str(&text),
                _ => self.items.push(ChatItem::Assistant(text)),
            },
            AgentEvent::Reasoning { text } => match self.items.last_mut() {
                Some(ChatItem::Thinking(existing)) => existing.push_str(&text),
                _ => self.items.push(ChatItem::Thinking(text)),
            },
            AgentEvent::ToolStart {
                call_id,
                name,
                input,
            } => {
                let (title, detail, path) = describe_tool(&name, &input);
                let code = is_cua(&name, &input)
                    .then(|| input["code"].as_str().map(String::from))
                    .flatten();
                self.items.push(ChatItem::Tool {
                    id: call_id,
                    title,
                    detail,
                    path,
                    output: None,
                    status: ToolStatus::Running,
                    code,
                    images: Vec::new(),
                });
            }
            AgentEvent::ToolEnd {
                call_id,
                ok,
                output: end_output,
                images: end_images,
            } => {
                let thread_id = self.id;
                let local = self.machine.is_none();
                let tool = self.items.iter_mut().rev().find_map(|item| match item {
                    ChatItem::Tool {
                        id,
                        output,
                        status,
                        images,
                        ..
                    } if *id == call_id => Some((output, status, images)),
                    _ => None,
                });
                if let Some((output, status, images)) = tool {
                    *status = if ok { ToolStatus::Done } else { ToolStatus::Failed };
                    *images = end_images
                        .iter()
                        .enumerate()
                        .filter_map(|(ix, image)| save_image(thread_id, &call_id, ix, image))
                        .collect();
                    // An image too big to send inline (agl's limit is 4 MB of
                    // base64) is still on disk where the tool saved it, and
                    // the output names it (Codex's image generation does).
                    if images.is_empty() && local && end_images.iter().any(|image| image.omitted) {
                        let saved = PathBuf::from(end_output.trim());
                        if saved.is_absolute() && is_image_path(&saved) && saved.is_file() {
                            images.push(saved);
                        }
                    }
                    *output = (!end_output.is_empty()).then_some(end_output);
                }
            }
            AgentEvent::PermissionRequest {
                request_id,
                tool,
                title,
                input,
                options,
                ..
            } => {
                let (verb, detail, _) = describe_tool(&tool, &input);
                let title = if title.is_empty() { verb } else { title };
                self.items.push(ChatItem::Approval {
                    request_id,
                    title,
                    detail,
                    options,
                    decision: None,
                });
            }
            AgentEvent::PermissionResolved {
                request_id: resolved,
                decision: answer,
                ..
            } => {
                for item in self.items.iter_mut().rev() {
                    if let ChatItem::Approval {
                        request_id,
                        decision,
                        ..
                    } = item
                        && *request_id == resolved {
                            *decision = Some(answer);
                            break;
                        }
                }
            }
            AgentEvent::QuestionRequest {
                request_id,
                questions,
                ..
            } => {
                self.items.push(ChatItem::Question {
                    request_id,
                    questions,
                    answers: None,
                    resolved_by: None,
                });
            }
            AgentEvent::QuestionResolved {
                request_id: resolved,
                answers: raw_answers,
                by,
            } => {
                let parsed: HashMap<String, Vec<String>> = raw_answers
                    .as_object()
                    .map(|obj| {
                        obj.iter()
                            .map(|(k, v)| {
                                let vals = match v {
                                    serde_json::Value::String(s) => vec![s.clone()],
                                    serde_json::Value::Array(arr) => arr
                                        .iter()
                                        .filter_map(|x| x.as_str().map(String::from))
                                        .collect(),
                                    _ => Vec::new(),
                                };
                                (k.clone(), vals)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for item in self.items.iter_mut().rev() {
                    if let ChatItem::Question {
                        request_id,
                        answers,
                        resolved_by,
                        ..
                    } = item
                        && *request_id == resolved
                    {
                        if !parsed.is_empty() {
                            *answers = Some(parsed);
                        }
                        *resolved_by = Some(by);
                        break;
                    }
                }
            }
            AgentEvent::Plan { entries } => {
                let entries: Vec<PlanEntry> = entries
                    .as_array()
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(|e| {
                                Some(PlanEntry {
                                    content: e["content"].as_str()?.to_string(),
                                    status: e["status"].as_str().unwrap_or("pending").to_string(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // One plan per turn, updated in place.
                let turn_start = self
                    .items
                    .iter()
                    .rposition(|item| matches!(item, ChatItem::User(_)))
                    .unwrap_or(0);
                match self.items[turn_start..]
                    .iter_mut()
                    .find(|item| matches!(item, ChatItem::Plan(_)))
                {
                    Some(ChatItem::Plan(existing)) => *existing = entries,
                    _ => self.items.push(ChatItem::Plan(entries)),
                }
            }
            AgentEvent::Info { native_id: Some(id), .. } => {
                self.native_ids.insert(self.agent.clone(), id);
            }
            AgentEvent::Info { native_id: None, .. } => {}
            AgentEvent::TurnEnded {
                outcome,
                error,
                timing,
                usage,
                ..
            } => {
                self.finish_running_tools();
                if let Some(context) = usage.as_ref().and_then(ContextUsage::from_turn) {
                    self.context = Some(context);
                }
                match outcome.as_str() {
                    "completed" => {
                        // Some agents (OMP over ACP) report a provider's
                        // refusal as the answer and end the turn normally.
                        if let Some(ChatItem::Assistant(text)) = self.items.last()
                            && let Some(message) = provider_error(text)
                        {
                            *self.items.last_mut().unwrap() = ChatItem::Error(message);
                        }
                    }
                    "aborted" => self.items.push(ChatItem::Error("Interrupted".into())),
                    _ => self.items.push(ChatItem::Error(
                        error.unwrap_or_else(|| "The turn failed".into()),
                    )),
                }
                let ms = timing.as_ref().and_then(|t| t["total_ms"].as_u64());
                let usage = usage.as_ref().and_then(|u| {
                    let previous = if u["total"].is_object() { self.previous_session_usage() } else { None };
                    TurnUsage::from_turn(u, previous)
                });
                self.items.push(ChatItem::TurnEnd {
                    ms,
                    at: Some(now_secs()),
                    usage,
                });
                self.seen.insert(self.agent.clone(), self.items.len());
            }
            AgentEvent::Error { message } => self.items.push(ChatItem::Error(message)),
            _ => {}
        }
    }

    /// Tools still running when a turn ends will never report back.
    pub fn finish_running_tools(&mut self) {
        for item in &mut self.items {
            if let ChatItem::Tool { status, .. } = item
                && *status == ToolStatus::Running {
                    *status = ToolStatus::Done;
                }
        }
    }
}

/// A Codex computer-use or browser-use call: JavaScript run by `cua_repl`.
fn is_cua(name: &str, input: &Value) -> bool {
    name.contains("cua_repl") || (name.ends_with(".js") && input["code"].is_string())
}

pub fn images_dir() -> Option<PathBuf> {
    Some(crate::paths::images())
}

/// Write a tool image to disk, so the transcript only keeps its path.
fn save_image(thread_id: u64, call_id: &str, ix: usize, image: &ToolImage) -> Option<PathBuf> {
    if image.omitted {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(image.data.as_bytes())
        .ok()?;
    let ext = match image.mime_type.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let call: String = call_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let dir = images_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{thread_id}-{call}-{ix}.{ext}"));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}


pub fn kept_here(machine: Option<&str>) -> bool {
    machine.is_none_or(|m| crate::ssh::is_ssh(m) && !crate::ssh::keeps_own(m))
}

/// A cheap measure of how much an item shows, which changes whenever it
/// grows or changes state: to notice changes without comparing contents.
pub fn item_weight(item: &ChatItem) -> usize {
    let text = |t: &Option<String>| t.as_ref().map_or(0, String::len);
    match item {
        ChatItem::User(message) => message.text.len() + message.images.len(),
        ChatItem::Assistant(t) | ChatItem::Thinking(t) | ChatItem::Error(t) => t.len(),
        ChatItem::Tool { title, detail, output, status, code, images, .. } => {
            title.len() + text(detail) + text(output) + text(code) + images.len() + (*status as usize) * 1_000_003
        }
        ChatItem::Approval { title, detail, options, decision, .. } => {
            title.len() + text(detail) + options.len() + text(decision) * 7 + usize::from(decision.is_some())
        }
        ChatItem::Question { questions, answers, resolved_by, .. } => {
            questions.len() * 13
                + answers.as_ref().map_or(0, HashMap::len) * 7
                + text(resolved_by)
                + usize::from(resolved_by.is_some())
        }
        ChatItem::Plan(entries) => entries.len() + format!("{entries:?}").len(),
        ChatItem::TurnEnd { ms, at, .. } => ms.unwrap_or(0) as usize ^ at.unwrap_or(0) as usize,
        ChatItem::Handoff { from_label, to_label, .. } => from_label.len() + to_label.len(),
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}



/// "4:38 PM" today, "Oct 12, 4:38 PM" before that, in local time.
pub fn clock_time(secs: u64) -> String {
    use chrono::{Datelike as _, Local, TimeZone as _, Timelike as _};
    let local = |secs: u64| Local.timestamp_opt(secs as i64, 0).single();
    let (Some(tm), Some(today)) = (local(secs), local(now_secs())) else {
        return String::new();
    };
    let hour = match tm.hour() % 12 {
        0 => 12,
        h => h,
    };
    let time = format!("{hour}:{:02}", tm.minute());
    let clock = tf(if tm.hour() < 12 { "{time} AM" } else { "{time} PM" }, &[("time", time)]);
    if tm.date_naive() == today.date_naive() {
        return clock;
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    tf(
        "{month} {day}, {clock}",
        &[
            ("month", t(MONTHS[tm.month0() as usize]).to_string()),
            ("day", tm.day().to_string()),
            ("clock", clock),
        ],
    )
}

pub fn relative_time(secs: u64) -> String {
    let elapsed = now_secs().saturating_sub(secs);
    match elapsed {
        0..60 => t("now").into(),
        60..3600 => tf("{n}m", &[("n", (elapsed / 60).to_string())]),
        3600..86400 => tf("{n}h", &[("n", (elapsed / 3600).to_string())]),
        _ => tf("{n}d", &[("n", (elapsed / 86400).to_string())]),
    }
}

