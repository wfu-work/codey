//! Workspace, project metadata, and persisted Store state.

use super::*;

/// Returned by [`Store::begin_task_run`] when another process on the same
/// SQLite database already claimed the scheduled slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlreadyClaimed;

/// The order of the sidebar's projects when threads are grouped by project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSort {
    /// As they were added, the newest first: a project stays where it is
    /// whatever its threads do.
    #[default]
    Added,
    Name,
    /// The one with the most recent thread first; it moves as threads run.
    Recent,
}

pub(super) fn default_true() -> bool {
    true
}

/// How the Agent sidebar arranges its navigation tabs and content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarLayout {
    /// Tabbar in a pill at the bottom of the sidebar (default).
    #[default]
    Bottom,
    /// Vertical icon rail on the left edge of the sidebar.
    Left,
    /// No tabbar: show all enabled sections together in a single list.
    List,
}

/// Which sections appear in the Agent sidebar's bottom tabbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarTabs {
    #[serde(default = "default_true")]
    pub projects: bool,
    #[serde(default = "default_true")]
    pub chats: bool,
    #[serde(default = "default_true")]
    pub bots: bool,
    #[serde(default = "default_true")]
    pub terminal: bool,
}

impl Default for SidebarTabs {
    fn default() -> Self {
        Self {
            projects: true,
            chats: true,
            bots: true,
            terminal: true,
        }
    }
}

impl SidebarTabs {
    pub fn normalized(mut self) -> Self {
        if !self.projects && !self.chats && !self.bots && !self.terminal {
            self.projects = true;
        }
        self
    }

    pub fn enabled_count(self) -> usize {
        usize::from(self.projects)
            + usize::from(self.chats)
            + usize::from(self.bots)
            + usize::from(self.terminal)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default = "default_access")]
    pub access: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Starred models, as (agent, model id).
    #[serde(default)]
    pub favorites: Vec<(String, String)>,
    /// Projects opened, most recent first.
    #[serde(default)]
    pub projects: Vec<PathBuf>,
    /// The project open when Codey last ran; reopened on a plain launch.
    #[serde(default)]
    pub last_project: Option<PathBuf>,
    /// The sidebar tab last shown: "code" or "chat".
    #[serde(default)]
    pub tab: Option<String>,
    /// The color theme: "system" or a built-in theme id.
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub typography: Typography,
    #[serde(default)]
    pub threads: Vec<Thread>,
    /// The nex device new threads run on; `None` is this machine.
    #[serde(default)]
    pub machine: Option<String>,
    /// The agents offered when starting or switching a thread; the others
    /// stay installed but out of the way. Codex and Claude Code at first.
    #[serde(default = "default_enabled_agents")]
    pub enabled_agents: Vec<String>,
    /// Per-device enabled agents for other machines, by device id. A device
    /// without an entry here falls back to `enabled_agents`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub remote_enabled_agents: HashMap<String, Vec<String>>,
    /// Arguments appended to each agent's launch arguments on this machine,
    /// by agent id (Settings → Agents).
    #[serde(default)]
    pub agent_args: HashMap<String, Vec<String>>,
    /// Which sidebar tabs (Projects, Chats, Bots) are shown.
    #[serde(default)]
    pub sidebar_tabs: SidebarTabs,
    /// Where the sidebar tabbar is placed, or whether sections stack in one list.
    #[serde(default)]
    pub sidebar_layout: SidebarLayout,
    /// The interface language's tag, or `None` to follow the system.
    #[serde(default)]
    pub language: Option<String>,
    /// Auto-archive inactive threads after this many days (`None` disables).
    #[serde(default = "default_auto_archive_days")]
    pub auto_archive_days: Option<u16>,
    /// When to compact idle Claude threads over 200k tokens.
    #[serde(default)]
    pub idle_compaction: super::IdleCompaction,
    #[serde(default)]
    pub flat_project_threads: bool,
    #[serde(default)]
    pub project_sort: ProjectSort,
    /// Each project's row of open tabs.
    #[serde(default)]
    pub tabs: Vec<crate::chat_tabs::TabSet>,
    /// The folder last picked on each other machine, by device id.
    #[serde(default)]
    pub remote_dirs: std::collections::HashMap<String, PathBuf>,
    /// Workspaces, each on one device, as Termany has them.
    #[serde(default)]
    pub workspaces: Vec<Workspace>,
    /// The workspace a new window shows: the one used last.
    #[serde(default)]
    pub active_workspace: Option<String>,
    /// The workspaces open in windows when Codey last quit, to open again.
    #[serde(default)]
    pub windows: Vec<String>,
    /// Each workspace's theme, by workspace id, kept on this device; one with
    /// none shows `theme`.
    #[serde(default)]
    pub workspace_themes: HashMap<String, String>,
    /// The bots made on this device.
    #[serde(default)]
    pub bots: Vec<crate::bots::Bot>,
    /// The groups of bots made on this device; each has a chat.
    #[serde(default)]
    pub groups: Vec<crate::bots::Group>,
    /// The scheduled tasks this device runs: the `scheduled_tasks` table.
    #[serde(skip)]
    pub tasks: Vec<crate::tasks::ScheduledTask>,
    /// The table's [`Db::tasks_stamp`] when `tasks` was last read from it.
    #[serde(skip)]
    pub(super) tasks_stamp: (i64, i64),
    #[serde(skip)]
    pub db: Option<Db>,
}

/// A workspace: projects and conversations on one device, under a name and
/// an icon. One on another device is that device's own record, mounted
/// here: its name, icon and projects come from there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub title: String,
    /// An emoji, or `None` for the title's initial.
    #[serde(default)]
    pub icon: Option<String>,
    /// The device it lives on; `None` is this one.
    #[serde(default)]
    pub device: Option<String>,
    /// That device's name, for while it is offline.
    #[serde(default)]
    pub device_name: Option<String>,
    /// Its projects, beyond the folders its threads work in.
    #[serde(default)]
    pub projects: Vec<PathBuf>,
    /// The names given to its projects, by folder; one without a name
    /// shows its folder's.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub project_names: HashMap<PathBuf, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub project_icons: HashMap<PathBuf, ProjectIcon>,
    /// Projects removed from the list. Their folders and conversations are
    /// kept, so a folder is not listed again just for the threads that
    /// worked in it, until it is added back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_projects: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProjectIcon {
    Emoji(String),
    Png(String),
}

/// Every named project's name, by folder, for whatever shows a project:
/// kept current as the store loads and saves.
pub(super) static PROJECT_NAMES: std::sync::RwLock<Option<HashMap<PathBuf, String>>> = std::sync::RwLock::new(None);

/// What a project is called: the name it was given, else its folder's.
pub fn project_label(project: &std::path::Path) -> String {
    if let Some(name) = PROJECT_NAMES.read().unwrap().as_ref().and_then(|names| names.get(project)) {
        return name.clone();
    }
    folder_label(project)
}

/// A folder's own name.
pub fn folder_label(folder: &std::path::Path) -> String {
    folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| folder.display().to_string())
}

impl Workspace {
    /// List `project`, first; one removed before is back.
    pub fn add_project(&mut self, project: &std::path::Path) {
        self.removed_projects.retain(|p| p != project);
        if !self.projects.iter().any(|p| p == project) {
            self.projects.insert(0, project.to_path_buf());
        }
    }

    /// Take `project` off the list, with the name it was given. Its
    /// conversations stay, out of sight until it is added again.
    pub fn remove_project(&mut self, project: &std::path::Path) {
        self.projects.retain(|p| p != project);
        self.project_names.remove(project);
        self.project_icons.remove(project);
        if !self.removed_projects.iter().any(|p| p == project) {
            self.removed_projects.push(project.to_path_buf());
        }
    }

    /// Whether `project` was removed from the list.
    pub fn removed(&self, project: &std::path::Path) -> bool {
        self.removed_projects.iter().any(|p| p == project)
    }

    pub fn new(title: String, icon: Option<String>, device: Option<String>, device_name: Option<String>) -> Self {
        Self {
            id: crate::ids::new(crate::ids::WORKSPACE),
            title,
            icon,
            device,
            device_name,
            projects: Vec::new(),
            project_names: HashMap::new(),
            project_icons: HashMap::new(),
            removed_projects: Vec::new(),
        }
    }

    /// Whether `id` may be deleted: every device keeps at least one
    /// workspace. A server reached over SSH need not: its workspaces are
    /// kept here alone, and go with their conversations (it may be gone
    /// from Settings, and they are all that is left of it).
    pub fn deletable(all: &[Workspace], id: &str) -> bool {
        let Some(ws) = all.iter().find(|w| w.id == id) else { return false };
        ws.on_ssh_server() || all.iter().any(|w| w.id != ws.id && w.device == ws.device)
    }

    /// Whether it lives on a server reached over SSH (see `crate::ssh`).
    pub fn on_ssh_server(&self) -> bool {
        self.device.as_deref().is_some_and(|m| crate::ssh::is_ssh(m) && !crate::ssh::keeps_own(m))
    }
}

impl Store {
    pub fn bot(&self, id: &str) -> Option<&crate::bots::Bot> {
        self.bots.iter().find(|b| b.id == id)
    }

    pub fn group(&self, id: &str) -> Option<&crate::bots::Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    /// The group `thread` is the chat of.
    pub fn group_of(&self, thread: &Thread) -> Option<&crate::bots::Group> {
        self.group(thread.group.as_ref()?.group.as_deref()?)
    }

    /// The workspace `bot` shows in: the one it names when that is one of
    /// its device's here, else its device's first.
    pub fn bot_workspace(&self, bot: &crate::bots::Bot) -> Option<&Workspace> {
        let mut on_device = self.workspaces.iter().filter(|w| w.device == bot.device);
        let first = on_device.clone().next();
        bot.workspace.as_ref().and_then(|id| on_device.find(|w| &w.id == id)).or(first)
    }

    /// The workspace the window shows.
    pub fn active_workspace(&self) -> Option<&Workspace> {
        let id = self.active_workspace.as_ref()?;
        self.workspaces.iter().find(|w| &w.id == id)
    }

    /// Close the tabs showing a thread of another workspace: each workspace's
    /// row of tabs holds its own threads only.
    pub fn drop_foreign_tabs(&mut self) {
        let homes: std::collections::HashMap<u64, Option<String>> =
            self.threads.iter().map(|t| (t.id, self.workspace_of(t).map(|w| w.id.clone()))).collect();
        for set in &mut self.tabs {
            let Some(workspace) = set.workspace.clone() else { continue };
            // A thread not known (yet) is left to the sweep of gone threads.
            set.retain_threads(|id| homes.get(&id).is_none_or(|home| home.as_ref() == Some(&workspace)));
        }
    }

    /// Discard tabs that this desktop cannot open, including tabs saved before workspaces.
        pub fn close_hidden_chat_tabs(&mut self) {
        let hidden: std::collections::HashSet<_> =
            self.threads.iter().filter(|thread| !thread.can_open_chat()).map(|thread| thread.id).collect();
        if !hidden.is_empty() {
            for set in &mut self.tabs {
                set.retain_threads(|id| !hidden.contains(&id));
            }
        }
    }

    /// The workspace `thread` shows in: the one it names when that is one
    /// of its device's here, else its device's first.
    pub fn workspace_of(&self, thread: &Thread) -> Option<&Workspace> {
        let mut on_device = self.workspaces.iter().filter(|w| w.device == thread.machine);
        let first = on_device.clone().next();
        thread
            .workspace
            .as_ref()
            .and_then(|id| on_device.find(|w| &w.id == id))
            .or(first)
    }

    /// Give every device that threads run on a workspace, so nothing from
    /// before workspaces goes missing; and pick one to show.
    pub fn ensure_workspaces(&mut self, this_device: &str) {
        if !self.workspaces.iter().any(|w| w.device.is_none()) {
            let mut local = Workspace::new(this_device.to_string(), Some("⭐".into()), None, None);
            local.projects = self.projects.clone();
            self.workspaces.insert(0, local);
        }
        let mut machines: Vec<(String, Option<String>)> = Vec::new();
        for thread in &self.threads {
            if let Some(machine) = &thread.machine
                && !machines.iter().any(|(m, _)| m == machine) {
                    machines.push((machine.clone(), thread.machine_name.clone()));
                }
        }
        for (machine, name) in machines {
            if !self.workspaces.iter().any(|w| w.device.as_deref() == Some(machine.as_str())) {
                let title = name.clone().unwrap_or_else(|| machine.clone());
                self.workspaces.push(Workspace::new(title, Some("💻".into()), Some(machine), name));
            }
        }
        if self.active_workspace().is_none() {
            // Where the window was: the device new threads ran on.
            let id = self
                .workspaces
                .iter()
                .find(|w| w.device == self.machine)
                .or(self.workspaces.first())
                .map(|w| w.id.clone());
            self.active_workspace = id;
        }
    }
}

pub(super) fn default_enabled_agents() -> Vec<String> {
    vec!["codex".into(), "claude".into()]
}

pub(super) fn default_access() -> String {
    "full".into()
}

fn default_auto_archive_days() -> Option<u16> {
    super::DEFAULT_AUTO_ARCHIVE_DAYS
}

impl Default for Store {
    fn default() -> Self {
        Self {
            agent: None,
            access: default_access(),
            model: None,
            effort: None,
            favorites: Vec::new(),
            projects: Vec::new(),
            last_project: None,
            tab: None,
            theme: None,
            typography: Default::default(),
            threads: Vec::new(),
            machine: None,
            tabs: Vec::new(),
            sidebar_tabs: SidebarTabs::default(),
            sidebar_layout: SidebarLayout::default(),
            language: None,
            auto_archive_days: super::DEFAULT_AUTO_ARCHIVE_DAYS,
            idle_compaction: super::IdleCompaction::default(),
            flat_project_threads: false,
            project_sort: ProjectSort::default(),
            agent_args: HashMap::new(),
            enabled_agents: default_enabled_agents(),
            remote_enabled_agents: HashMap::new(),
            remote_dirs: Default::default(),
            workspaces: Vec::new(),
            active_workspace: None,
            windows: Vec::new(),
            workspace_themes: HashMap::new(),
            bots: Vec::new(),
            groups: Vec::new(),
            tasks: Vec::new(),
            tasks_stamp: (0, 0),
            db: None,
        }
    }
}

/// The message of a provider error an agent passed off as its answer, like
/// `400 {"type":"error","error":{"message":"Your credit balance is too low…"}}`
/// or `API Error: 529 {"error":{…}}`; `None` for anything else.
pub fn provider_error(text: &str) -> Option<String> {
    let text = text.trim();
    let brace = text.find('{')?;
    let prefix = text[..brace].trim();
    // Only a short lead-in: a status code, maybe "API Error:".
    if prefix.len() > 40 {
        return None;
    }
    let status = prefix
        .split(|c: char| !c.is_ascii_digit())
        .find(|n| n.len() == 3 && matches!(n.as_bytes()[0], b'4' | b'5'));
    if status.is_none() && !prefix.is_empty() && !prefix.to_ascii_lowercase().contains("error") {
        return None;
    }
    let mut values = serde_json::Deserializer::from_str(&text[brace..]).into_iter::<Value>();
    let json = values.next()?.ok()?;
    let error = json.get("error")?;
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str())
        .or_else(|| json.get("message").and_then(Value::as_str))?;
    Some(match status {
        Some(code) => format!("{message} ({code})"),
        None => message.to_string(),
    })
}

/// Remove what Codey keeps for a thread on disk: the images its tools
/// saved and the user pasted, and its working folder if it had no project.
pub fn delete_thread_files(thread: &Thread) {
    if thread.is_group_chat() {
        // The group's profile and workspace; a folder chosen for it stays.
        if thread.machine.is_none()
            && let Some(group) = thread.group.as_ref().and_then(|c| c.group.as_deref())
        {
            let _ = std::fs::remove_dir_all(crate::paths::group_dir(group));
        }
    } else if thread.project.is_none() && thread.machine.is_none() && !thread.is_bot_space() {
        // A bot's thread leaves its chat's workspace to the chat.
        let _ = std::fs::remove_dir_all(thread.own_dir());
    }
    for item in &thread.items {
        let images = match item {
            ChatItem::Tool { images, .. } => images,
            ChatItem::User(message) => &message.images,
            _ => continue,
        };
        for path in images {
            // Only files Codey saved; never an image the user pointed at.
            if path.starts_with(crate::paths::images()) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Whether a file looks like an image an agent can open.
pub fn is_image_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp"
            )
        })
}

impl Store {
    /// Open `~/.codey/codey.db`.
    pub fn load() -> Self {
        let path = crate::paths::database();
        let mut store = match Db::open(&path) {
            Ok(db) => Store {
                agent: db.setting("agent").flatten(),
                access: db.setting("access").unwrap_or_else(default_access),
                model: db.setting("model").flatten(),
                effort: db.setting("effort").flatten(),
                favorites: db.setting("favorites").unwrap_or_default(),
                projects: db.setting("projects").unwrap_or_default(),
                last_project: db.setting("last_project").flatten(),
                tab: db.setting("sidebar_tab").flatten(),
                sidebar_tabs: db.setting::<SidebarTabs>("sidebar_tabs").unwrap_or_default().normalized(),
                sidebar_layout: db.setting("sidebar_layout").unwrap_or_default(),
                theme: db.setting("theme").flatten(),
                typography: db.setting("typography").unwrap_or_default(),
                threads: db.load_threads(),
                machine: db.setting("machine").flatten(),
                tabs: db.setting("tabs").unwrap_or_default(),
                language: db.setting("language").flatten(),
                auto_archive_days: db
                    .setting::<Option<u16>>("auto_archive_days")
                    .unwrap_or(super::DEFAULT_AUTO_ARCHIVE_DAYS),
                idle_compaction: db.setting("idle_compaction").unwrap_or_default(),
                flat_project_threads: db.setting("flat_project_threads").unwrap_or_default(),
                project_sort: db.setting("project_sort").unwrap_or_default(),
                agent_args: db.setting("agent_args").unwrap_or_default(),
                enabled_agents: db.setting("enabled_agents").unwrap_or_else(default_enabled_agents),
                remote_enabled_agents: db.setting("remote_enabled_agents").unwrap_or_default(),
                remote_dirs: db.setting("remote_dirs").unwrap_or_default(),
                workspaces: db.setting("workspaces").unwrap_or_default(),
                active_workspace: db.setting("active_workspace").flatten(),
                windows: db.setting("windows").unwrap_or_default(),
                workspace_themes: db.setting("workspace_themes").unwrap_or_default(),
                bots: db.setting("bots").unwrap_or_default(),
                groups: db.setting("groups").unwrap_or_default(),
                tasks: db.load_tasks(),
                tasks_stamp: db.tasks_stamp(),
                db: Some(db),
            },
            Err(err) => {
                eprintln!("codey: cannot open the database: {err}");
                Store::default()
            }
        };
        store.drop_other_devices();
        store.migrate_isolated_agent_sessions();
        // Threads are written off the UI thread from now on.
        if let Some(db) = &store.db {
            crate::db::start_writer(db, &path);
        }
        store.publish_project_names();
        store
    }

    /// What another device keeps is shown only while it is connected,
    /// never from here: copies a former version kept are dropped (the next
    /// save deletes their rows).
    pub(super) fn drop_other_devices(&mut self) {
        self.threads.retain(|t| kept_here(t.machine.as_deref()));
        self.workspaces.retain(|w| kept_here(w.device.as_deref()));
        self.tasks.retain(|t| t.device.is_none());
        self.bots.retain(|b| b.device.is_none());
        self.groups.retain(|g| g.device.is_none());
    }

    /// One-time migration when local agents move to isolated data homes under
    /// `~/.codey/agent/agents/<agent>`: clears pre-isolation `native_ids` and
    /// `seen` cursors for isolated local agents so existing threads seamlessly
    /// continue via `handoff_context` in the isolated home instead of failing
    /// to resume an old native conversation from the user's own home.
    fn migrate_isolated_agent_sessions(&mut self) {
        let Some(db) = self.db.as_ref() else { return };
        if db.setting::<u32>("agent_isolation_version").unwrap_or(0) >= 1 {
            return;
        }
        let changed = clear_legacy_isolated_native_ids(&mut self.threads, crate::agl_bridge::is_agent_isolated);
        if changed && let Err(err) = db.save_threads(&self.threads) {
            eprintln!("codey: could not save migrated threads for agent isolation: {err}");
            return;
        }
        db.set_setting("agent_isolation_version", &1u32);
    }
}

pub(super) fn clear_legacy_isolated_native_ids(
    threads: &mut [Thread],
    is_isolated: impl Fn(&str) -> bool,
) -> bool {
    let mut changed = false;
    for thread in threads.iter_mut() {
        if thread.machine.is_some() {
            continue;
        }
        let to_clear: Vec<String> = thread
            .native_ids
            .keys()
            .filter(|agent| is_isolated(agent))
            .cloned()
            .collect();
        for agent in to_clear {
            thread.native_ids.remove(&agent);
            thread.seen.remove(&agent);
            changed = true;
        }
    }
    changed
}

impl Store {

    /// Drop ordinary threads that have no transcript items (e.g. left over
    /// after a first turn failed before starting and the service restarted).
    pub fn drop_empty_threads(&mut self) -> bool {
        let before = self.threads.len();
        self.threads.retain(|t| t.is_bot_space() || !t.items.is_empty());
        self.threads.len() != before
    }

    /// Tell [`project_label`] what the projects are called. This device's
    /// names win where a folder of the same path is named elsewhere too.
    pub fn publish_project_names(&self) {
        *PROJECT_NAMES.write().unwrap() = Some(self.project_names());
    }

    pub(super) fn project_names(&self) -> HashMap<PathBuf, String> {
        let mut names = HashMap::new();
        for remote in [true, false] {
            for ws in self.workspaces.iter().filter(|w| w.device.is_some() == remote) {
                names.extend(ws.project_names.iter().map(|(folder, name)| (folder.clone(), name.clone())));
            }
        }
        names
    }

    /// Open a run of task `id` (see [`Db::begin_task_run`]): its record,
    /// when one could be kept. `Err(AlreadyClaimed)` when another Codey on
    /// this database already took the run that was due at `due_at`.
    pub fn begin_task_run(&self, id: &str, due_at: Option<i64>) -> Result<Option<i64>, AlreadyClaimed> {
        let Some(db) = &self.db else { return Ok(None) };
        match db.begin_task_run(id, due_at, now_secs() as i64) {
            Ok(None) if due_at.is_some() => Err(AlreadyClaimed),
            Ok(run) => Ok(run),
            // Running without a record beats not running: the claim only guards a rare overlap.
            Err(err) => {
                eprintln!("codey: recording a scheduled run failed: {err}");
                Ok(None)
            }
        }
    }

    pub fn finish_task_run(&self, run: i64, status: crate::tasks::RunStatus, error: Option<&str>, thread: Option<u64>) {
        if let Some(db) = &self.db {
            db.finish_task_run(run, status, error, thread, now_secs() as i64);
        }
    }

    pub fn record_missed_run(&self, id: &str, due_at: i64, error: &str) {
        if let Some(db) = &self.db {
            db.record_missed_run(id, due_at, error, now_secs() as i64);
        }
    }

    pub fn fail_open_task_runs(&self, id: &str, error: &str) {
        if let Some(db) = &self.db {
            db.fail_open_task_runs(id, error, now_secs() as i64);
        }
    }

    /// Take the scheduled tasks as another Codey on this database last
    /// wrote them, when any row changed; whether they differ from these.
    pub fn reload_tasks(&mut self) -> bool {
        let Some(db) = &self.db else { return false };
        let stamp = db.tasks_stamp();
        if stamp == self.tasks_stamp {
            return false;
        }
        let mut tasks = db.load_tasks();
        let remote: Vec<_> = self.tasks.iter().filter(|t| t.device.is_some()).cloned().collect();
        tasks.extend(remote);
        let changed = tasks != self.tasks;
        self.tasks = tasks;
        self.tasks_stamp = stamp;
        changed
    }

    /// Write what changed.
    pub fn save(&self) {
        self.publish_project_names();
                if crate::desktop_core::is_client() {
            if let Err(err) = crate::desktop_core::client::save(self) {
                eprintln!("codey: saving desktop changes: {err:#}");
            }
            return;
        }
        let Some(db) = &self.db else { return };
        db.set_setting("agent", &self.agent);
        db.set_setting("access", &self.access);
        db.set_setting("model", &self.model);
        db.set_setting("effort", &self.effort);
        db.set_setting("favorites", &self.favorites);
        db.set_setting("projects", &self.projects);
        db.set_setting("last_project", &self.last_project);
        db.set_setting("sidebar_tab", &self.tab);
        db.set_setting("sidebar_tabs", &self.sidebar_tabs);
        db.set_setting("sidebar_layout", &self.sidebar_layout);
        db.set_setting("theme", &self.theme);
        db.set_setting("typography", &self.typography);
        db.set_setting("machine", &self.machine);
        db.set_setting("tabs", &self.tabs);
        db.set_setting("language", &self.language);
        db.set_setting("auto_archive_days", &self.auto_archive_days);
        db.set_setting("idle_compaction", &self.idle_compaction);
        db.set_setting("flat_project_threads", &self.flat_project_threads);
        db.set_setting("project_sort", &self.project_sort);
        db.set_setting("agent_args", &self.agent_args);
        db.set_setting("enabled_agents", &self.enabled_agents);
        db.set_setting("remote_enabled_agents", &self.remote_enabled_agents);
        db.set_setting("remote_dirs", &self.remote_dirs);
        let workspaces: Vec<&Workspace> = self.workspaces.iter().filter(|w| kept_here(w.device.as_deref())).collect();
        db.set_setting("workspaces", &workspaces);
        db.set_setting("active_workspace", &self.active_workspace);
        db.set_setting("windows", &self.windows);
        db.set_setting("workspace_themes", &self.workspace_themes);
        let bots: Vec<&crate::bots::Bot> = self.bots.iter().filter(|b| b.device.is_none()).collect();
        db.set_setting("bots", &bots);
        let groups: Vec<&crate::bots::Group> = self.groups.iter().filter(|g| g.device.is_none()).collect();
        db.set_setting("groups", &groups);
        let local_tasks: Vec<crate::tasks::ScheduledTask> =
            self.tasks.iter().filter(|t| t.device.is_none()).cloned().collect();
        if let Err(err) = db.save_tasks(&local_tasks) {
            eprintln!("codey: saving scheduled tasks failed: {err}");
        }
        // A copy is cheap next to serializing every item to see what changed;
        // that happens on the writer's thread. Ordinary threads with no items
        // stay in memory only while their first prompt is in flight so a failed
        // launch never leaves an empty ghost thread across restarts.
        let threads: Vec<Thread> = self
            .threads
            .iter()
            .filter(|t| kept_here(t.machine.as_deref()) && (t.is_bot_space() || !t.items.is_empty()))
            .cloned()
            .collect();
        if !crate::db::save_in_background(threads.clone())
            && let Err(err) = db.save_threads(&threads) {
                eprintln!("codey: saving threads failed: {err}");
            }
        // Serve the threads that run here; write others back to their device.
        crate::sync::saved(&self.threads);
        crate::sync::saved_workspaces(&self.workspaces);
        crate::sync::saved_bots(&self.bots, &self.groups);
    }

    /// Enabled agent ids for `machine` (`None` is this device). Remote devices
    /// that haven't been customized yet inherit this device's `enabled_agents`.
    pub fn enabled_agents_for(&self, machine: Option<&str>) -> &[String] {
        match machine {
            Some(id) => self
                .remote_enabled_agents
                .get(id)
                .map(Vec::as_slice)
                .unwrap_or(&self.enabled_agents),
            None => &self.enabled_agents,
        }
    }

    pub fn is_agent_enabled_for(&self, machine: Option<&str>, agent: &str) -> bool {
        self.enabled_agents_for(machine).iter().any(|a| a == agent)
    }

    pub fn set_agent_enabled_for(&mut self, machine: Option<&str>, agent: &str, enabled: bool) {
        let list = match machine {
            Some(id) => self
                .remote_enabled_agents
                .entry(id.to_owned())
                .or_insert_with(|| self.enabled_agents.clone()),
            None => &mut self.enabled_agents,
        };
        list.retain(|a| a != agent);
        if enabled {
            list.push(agent.to_owned());
        }
    }
}

/// Id prefix of the one workspace an older Codey (without workspaces)
/// offers: all of that device's conversations.
pub const LEGACY_WORKSPACE: &str = "legacy:";

/// The interface's font, as chosen in Settings.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Typography {
    pub family: Option<String>,
    pub size: u8,
}

impl Default for Typography {
    fn default() -> Self {
        Self { family: None, size: 14 }
    }
}

impl Typography {
    pub const SIZES: std::ops::RangeInclusive<u8> = 11..=20;
}
