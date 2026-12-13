//! Agent registry, custom executable/env overrides, copies, and connection tests.

use super::*;

/// The agent each copy made in Settings → Agents is a copy of, by the
/// copy's id: kept beside agl's configuration, as a copy's id (`agt_…`)
/// says nothing of it. Loaded on first use.
pub(super) static AGENT_COPIES: std::sync::RwLock<Option<HashMap<String, String>>> = std::sync::RwLock::new(None);

pub(super) fn agent_copies_file() -> std::path::PathBuf {
    crate::paths::home().join("agent-copies.json")
}

pub(super) fn load_agent_copies() -> Result<HashMap<String, String>> {
    match std::fs::read(agent_copies_file()) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(err) => Err(err.into()),
    }
}

/// Called under CONFIG_WRITE after the corresponding agent configuration is saved.
pub(super) fn update_agent_copy(agent: &str, source: Option<&str>) -> Result<()> {
    let mut copies = load_agent_copies()?;
    match source {
        Some(source) => {
            let base = base_among(&copies, source);
            copies.insert(agent.to_owned(), base);
        }
        None if copies.remove(agent).is_none() => return Ok(()),
        None => {}
    }
    crate::peer::write_secret(&agent_copies_file(), &copies)?;
    *AGENT_COPIES.write().unwrap() = Some(copies);
    Ok(())
}

/// Refresh the icon lookup when the service reports a new local agent list.
pub fn invalidate_agent_copies() {
    *AGENT_COPIES.write().unwrap() = None;
}

/// Resolve the built-in logo and launch defaults of a locally copied agent.
pub fn agent_base(agent: &str) -> String {
    if !agent.starts_with("agt_") {
        return agent.split_once("-profile-").map_or(agent, |(base, _)| base).to_owned();
    }
    if let Some(copies) = AGENT_COPIES.read().unwrap().as_ref() {
        return base_among(copies, agent);
    }
    let mut copies = AGENT_COPIES.write().unwrap();
    base_among(copies.get_or_insert_with(|| load_agent_copies().unwrap_or_default()), agent)
}

/// [`agent_base`] with `copies` noted: a copy noted there, or one named as
/// copies were before (`<agent>-profile-<uuid>`), else the agent itself.
pub(super) fn base_among(copies: &HashMap<String, String>, agent: &str) -> String {
    if let Some((base, _)) = agent.split_once("-profile-") {
        return base.to_string();
    }
    copies.get(agent).cloned().unwrap_or_else(|| agent.to_string())
}

/// The executable chosen for an agent on this machine, if any. It is kept
/// as agl's `custom_agents` entry of the same id: the built-in definition
/// (arguments, environment, protocol) with only its command replaced. An
/// entry that only adds environment keeps the agent's own command name.
pub fn agent_command(agent: &str) -> Option<String> {
    let cfg = agl::config::Config::load().ok()?;
    let entry = cfg.custom_agents.iter().find(|c| c.id == agent)?;
    let own = builtin_agent(agent).is_some_and(|d| d.commands.contains(&entry.command));
    (!own).then(|| entry.command.clone())
}

/// Variables set for an agent on this machine, beyond its built-in ones.
pub fn agent_env(agent: &str) -> Vec<(String, String)> {
    let Ok(cfg) = agl::config::Config::load() else { return Vec::new() };
    let Some(entry) = cfg.custom_agents.iter().find(|c| c.id == agent) else { return Vec::new() };
    let builtin = builtin_agent(&agent_base(agent)).map(|d| d.env).unwrap_or_default();
    let mut env: Vec<(String, String)> = entry
        .env
        .iter()
        .filter(|(k, v)| !builtin.iter().any(|(bk, bv)| bk == *k && bv == *v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    env.sort();
    env
}

/// Whether an agent's executable and environment can be chosen here: they
/// live in an agl `custom_agents` entry, which must keep how the agent is
/// driven. An agl from before its one-shot agents (Cursor, Pi) could be
/// moved reads such an entry as ACP, so those stay as found there.
pub fn agent_command_editable(agent: &str) -> bool {
    let Some(def) = builtin_agent(agent) else { return true };
    let probe = agl::config::CustomAgent {
        id: def.id.clone(),
        name: None,
        command: String::new(),
        args: Vec::new(),
        protocol: protocol_name(def.protocol).into(),
        env: Default::default(),
        icon: None,
    };
    let cfg = agl::config::Config { custom_agents: vec![probe], ..agl::config::Config::default() };
    agl::agents::registry(&cfg).iter().any(|d| d.id == def.id && d.protocol == def.protocol)
}

/// A protocol's name in a `custom_agents` entry.
pub fn protocol_name(protocol: agl::agents::Protocol) -> &'static str {
    use agl::agents::Protocol;
    match protocol {
        Protocol::Claude => "claude",
        Protocol::Codex => "codex",
        Protocol::Acp => "acp",
        Protocol::Cursor => "cursor",
        Protocol::Pi => "pi",
    }
}

pub fn parse_protocol(name: &str) -> Option<agl::agents::Protocol> {
    use agl::agents::Protocol;
    match name {
        "claude" => Some(Protocol::Claude),
        "codex" => Some(Protocol::Codex),
        "acp" => Some(Protocol::Acp),
        "cursor" => Some(Protocol::Cursor),
        "pi" => Some(Protocol::Pi),
        _ => None,
    }
}

/// Editable configuration for one agent on a machine (local or remote).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct AgentConfigSnapshot {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub custom_command: bool,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_true")]
    pub editable: bool,
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub builtin: bool,
}

fn default_true() -> bool {
    true
}

/// Snapshot of an agent's local configuration (without `args`, which live in `Store`).
pub fn local_agent_config(agent: &str, args: Vec<String>) -> AgentConfigSnapshot {
    let command = agent_command(agent);
    let custom_command = command.is_some();
    AgentConfigSnapshot {
        command,
        custom_command,
        env: agent_env(agent),
        args,
        editable: agent_command_editable(agent),
        base: agent_base(agent),
        builtin: builtin_agent_ids().contains(agent),
    }
}

/// Read an agent's editable configuration on `machine` (`None` = this device).
pub fn agent_config_on(
    machine: Option<String>,
    agent: String,
) -> impl Future<Output = Result<AgentConfigSnapshot>> + Send + 'static {
    spawn(async move {
        match machine {
            None => {
                let args = crate::db::Db::open(&crate::paths::database())
                    .ok()
                    .and_then(|db| db.setting::<HashMap<String, Vec<String>>>("agent_args"))
                    .and_then(|mut map| map.remove(&agent))
                    .unwrap_or_default();
                Ok(local_agent_config(&agent, args))
            }
            Some(machine) => {
                let reply = backend_for(Some(&machine), crate::sync::SERVICE)
                    .call("agents.config_get", json!({ "agent": agent }))
                    .await?;
                Ok(serde_json::from_value(reply)?)
            }
        }
    })
}

/// Save an agent's executable, environment, name, protocol, and extra arguments
/// on `machine` (`None` = this device).
#[allow(clippy::too_many_arguments)]
pub fn set_agent_launch_on(
    machine: Option<String>,
    agent: String,
    source: Option<String>,
    new_protocol: Option<agl::agents::Protocol>,
    name: String,
    command: Option<String>,
    env: Vec<(String, String)>,
    args: Vec<String>,
    set_launch: bool,
) -> impl Future<Output = Result<()>> + Send + 'static {
    spawn(async move {
        match machine {
            None => {
                if set_launch {
                    set_agent_launch(agent, source, new_protocol, name, command, env).await?;
                }
                Ok(())
            }
            Some(machine) => {
                let proto = new_protocol.map(protocol_name);
                backend_for(Some(&machine), crate::sync::SERVICE)
                    .call(
                        "agents.launch_set",
                        json!({
                            "agent": agent,
                            "source": source,
                            "new_protocol": proto,
                            "name": name,
                            "command": command,
                            "env": env,
                            "args": args,
                            "set_launch": set_launch,
                        }),
                    )
                    .await?;
                Ok(())
            }
        }
    })
}

/// Delete a custom or duplicated agent on `machine` (`None` = this device).
pub fn delete_agent_on(
    machine: Option<String>,
    agent: String,
) -> impl Future<Output = Result<()>> + Send + 'static {
    spawn(async move {
        match machine {
            None => delete_agent(agent).await,
            Some(machine) => {
                backend_for(Some(&machine), crate::sync::SERVICE)
                    .call("agents.delete", json!({ "agent": agent }))
                    .await?;
                Ok(())
            }
        }
    })
}

/// Reload agent homes and shell PATH on `machine` (`None` = this device).
pub async fn reload_environment_on(machine: Option<String>) {
    match machine {
        None => reload_environment().await,
        Some(machine) => {
            if backend_for(Some(&machine), crate::sync::SERVICE)
                .call("agents.reload_env", json!({}))
                .await
                .is_err()
            {
                let _ = backend(Some(&machine)).call("env.reload", json!({})).await;
            }
        }
    }
}

/// Official Antigravity CLI (`agy`) installation guide and one-click scripts.
const ANTIGRAVITY_CLI_GUIDE: &str = "https://antigravity.google/docs/getting-started#antigravity-cli";
const ANTIGRAVITY_CLI_INSTALL_UNIX: &str = "curl -fsSL https://antigravity.google/cli/install.sh | bash";
const ANTIGRAVITY_CLI_INSTALL_WINDOWS: &str = "irm https://antigravity.google/cli/install.ps1 | iex";

/// Whether only the agent's desktop application was found (no CLI binary yet).
pub fn agent_is_desktop_only(agent: &AgentInfo) -> bool {
    !agent.available && (agent.status == "desktop-only" || agent.desktop_app.is_some())
}

/// Fill in missing local CLI installer metadata that upstream `agl` does not
/// yet provide (currently Antigravity's `agy` CLI).
pub(super) fn enrich_agent_install(agent: &mut AgentInfo, windows: bool) {
    if agent.id != "antigravity" || agent.available {
        return;
    }
    let install = agent.install.get_or_insert_with(Default::default);
    if install.install_command.is_none() {
        install.install_command = Some(if windows {
            ANTIGRAVITY_CLI_INSTALL_WINDOWS.to_string()
        } else {
            ANTIGRAVITY_CLI_INSTALL_UNIX.to_string()
        });
    }
    if install.guide.is_none() || install.guide.as_deref() == Some("https://antigravity.google/") {
        install.guide = Some(ANTIGRAVITY_CLI_GUIDE.to_string());
    }
}

/// What an update check found for one agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentUpdate {
    /// The newest published version, when agl knows where to look.
    pub latest: Option<String>,
    /// The installed version is older than `latest`.
    pub available: bool,
}

/// Built-in upstream `agl` agents intentionally hidden from Codey.
pub const HIDDEN_BUILTIN_AGENTS: &[&str] = &["kiro", "kimi", "droid", "omp", "cursor"];

/// Whether `id` is one of the hidden built-in upstream agents.
pub fn is_hidden_builtin_agent(id: &str) -> bool {
    HIDDEN_BUILTIN_AGENTS.contains(&id)
}

/// Remove hidden built-in upstream agents from a detected agent list.
pub fn filter_visible_agents(agents: &mut Vec<AgentInfo>) {
    agents.retain(|agent| !is_hidden_builtin_agent(&agent.id));
}

pub fn builtin_agent_ids() -> &'static std::collections::HashSet<String> {
    static IDS: std::sync::OnceLock<std::collections::HashSet<String>> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        agl::agents::registry(&agl::config::Config::default()).into_iter().map(|agent| agent.id).collect()
    })
}

pub(super) fn builtin_agent(agent: &str) -> Option<agl::agents::AgentDef> {
    agl::agents::registry(&agl::config::Config::default()).into_iter().find(|d| d.id == agent)
}

/// The protocol an agent runs on this machine (built-in, copied, or custom).
pub fn agent_protocol(agent: &str) -> Option<agl::agents::Protocol> {
    let cfg = agl::config::Config::load().unwrap_or_default();
    agl::agents::find_def(&cfg, agent)
        .or_else(|| builtin_agent(&agent_base(agent)))
        .map(|def| def.protocol)
}

pub(super) static CONFIG_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Choose an agent's executable (`None` or blank: look it up on the PATH)
/// and the variables its processes start with, on this machine; agl then
/// re-reads its configuration. Both live in agl's `custom_agents` entry.
pub fn set_agent_launch(
    agent: String,
    source: Option<String>,
    new_protocol: Option<agl::agents::Protocol>,
    name: String,
    command: Option<String>,
    env: Vec<(String, String)>,
) -> impl Future<Output = Result<()>> + Send + 'static {
    spawn(async move {
        let command = command
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .map(|c| match c.strip_prefix("~/") {
                Some(rest) => std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest).to_string_lossy().into_owned(),
                None => c,
            });
        {
            let _write = CONFIG_WRITE.lock().unwrap();
            let mut cfg = agl::config::Config::load()?;
            if let Some(protocol) = new_protocol {
                let command = command.ok_or_else(|| anyhow!("an executable is required"))?;
                store_agent_entry(&mut cfg, agl::config::CustomAgent {
                    id: agent.clone(),
                    name: Some(name),
                    command,
                    args: Vec::new(),
                    protocol: protocol_name(protocol).into(),
                    env: env.into_iter().collect(),
                    icon: None,
                });
            } else {
                update_agent_launch(&mut cfg, agent.clone(), source.as_deref(), name, command, env)?;
            }
            cfg.save()?;
            if let Some(source) = &source {
                update_agent_copy(&agent, Some(source))?;
            }
        }
        backend(None).call("env.reload", json!({})).await?;
        Ok(())
    })
}

pub fn delete_agent(agent: String) -> impl Future<Output = Result<()>> + Send + 'static {
    spawn(async move {
        if builtin_agent_ids().contains(&agent) {
            bail!("cannot delete a built-in agent");
        }
        {
            let _write = CONFIG_WRITE.lock().unwrap();
            let mut cfg = agl::config::Config::load()?;
            cfg.custom_agents.retain(|entry| entry.id != agent);
            cfg.save()?;
            update_agent_copy(&agent, None)?;
        }
        backend(None).call("env.reload", json!({})).await?;
        Ok(())
    })
}

/// Look at this machine again after an agent CLI was installed, updated or
/// removed: agl re-reads the PATH a new terminal would get.
pub async fn reload_environment() {
    sync_agent_homes();
    let _ = backend(None).call("env.reload", json!({})).await;
}

pub(super) fn update_agent_launch(
    cfg: &mut agl::config::Config,
    agent: String,
    source: Option<&str>,
    name: String,
    command: Option<String>,
    env: Vec<(String, String)>,
) -> Result<()> {
    let base_id = source.unwrap_or(&agent);
    let builtin = builtin_agent(base_id);
    let def = agl::agents::find_def(cfg, base_id).ok_or_else(|| anyhow!("unknown agent {base_id}"))?;
    let default_def = builtin.as_ref().unwrap_or(&def);
    let default_env = builtin_agent(&agent_base(base_id)).map(|def| def.env).unwrap_or_default();
    let icon = cfg.custom_agents.iter().find(|c| c.id == base_id).and_then(|c| c.icon.clone());
    let command_override = command.is_some();
    let needs_entry = source.is_some() || builtin.is_none() || command_override
        || !env.is_empty() || name != default_def.name || icon.is_some();
    if needs_entry && !agent_command_editable(base_id) {
        bail!("this agent's executable and environment cannot be changed");
    }
    if needs_entry {
        let command = command
            .or_else(|| default_def.commands.iter().find(|c| agl::shellenv::which(c).is_some()).cloned())
            .or_else(|| default_def.commands.first().cloned())
            .ok_or_else(|| anyhow!("{base_id} has no command"))?;
        let mut merged: std::collections::HashMap<String, String> =
            default_env.into_iter().collect();
        merged.extend(env);
        store_agent_entry(cfg, agl::config::CustomAgent {
            id: agent,
            name: Some(name),
            command,
            args: def.args,
            protocol: protocol_name(def.protocol).into(),
            env: merged,
            icon,
        });
    } else {
        cfg.custom_agents.retain(|entry| entry.id != agent);
    }
    Ok(())
}

pub(super) fn store_agent_entry(cfg: &mut agl::config::Config, entry: agl::config::CustomAgent) {
    if let Some(existing) = cfg.custom_agents.iter_mut().find(|existing| existing.id == entry.id) {
        *existing = entry;
    } else {
        cfg.custom_agents.insert(0, entry);
    }
}

#[test]
pub(super) fn a_copy_is_of_the_agent_noted_or_named() {
    let copies: HashMap<String, String> = [("agt_1".to_string(), "claude".to_string())].into();
    // Noted when it was saved.
    assert_eq!(base_among(&copies, "agt_1"), "claude");
    // Named so, as copies were before.
    assert_eq!(base_among(&copies, "codex-profile-3f2a"), "codex");
    // An agent of its own, added or built in.
    assert_eq!(base_among(&copies, "agt_2"), "agt_2");
    assert_eq!(base_among(&copies, "gemini"), "gemini");
}

#[test]
pub(super) fn duplicate_agent_keeps_protocol_and_separates_config() {
    let mut cfg = agl::config::Config::default();
    let command = Some("/example/claude".to_string());
    update_agent_launch(
        &mut cfg, "claude".into(), None, "Claude Personal".into(), command.clone(),
        vec![("TEST_PROFILE".into(), "personal".into())],
    ).unwrap();
    update_agent_launch(
        &mut cfg, "claude-profile-test".into(), Some("claude"), "Claude Work".into(), command,
        vec![("TEST_PROFILE".into(), "work".into())],
    ).unwrap();

    let original = agl::agents::find_def(&cfg, "claude").unwrap();
    let copy = agl::agents::find_def(&cfg, "claude-profile-test").unwrap();
    assert_eq!(copy.commands, original.commands);
    assert!(copy.protocol == agl::agents::Protocol::Claude);
    assert_eq!(original.name, "Claude Personal");
    assert_eq!(copy.name, "Claude Work");
    assert_eq!(original.env, vec![("TEST_PROFILE".into(), "personal".into())]);
    assert_eq!(copy.env, vec![("TEST_PROFILE".into(), "work".into())]);
}

/// What the connection test asks for, and the answer it wants back.
pub(super) const TEST_PROMPT: &str = "Connection test. Reply with exactly CODEY_OK and nothing else. Do not use any tools.";
pub(super) const TEST_ANSWER: &str = "CODEY_OK";

/// Run one short turn with an agent on this machine, the way a thread
/// would (its executable and `extra_args` included), and time it. This
/// uses the agent's own account, so it may use a little of its quota.
pub fn test_agent(agent: String, extra_args: Vec<String>) -> impl Future<Output = Result<Duration>> + Send + 'static {
    spawn(async move {
        let started = Instant::now();
        let dir = std::env::temp_dir().join("codey-agent-test");
        std::fs::create_dir_all(&dir)?;
        let local = backend(None);
        let ephemeral = matches!(
            agent_protocol(&agent),
            Some(agl::agents::Protocol::Claude | agl::agents::Protocol::Codex)
        );
        let meta = local
            .open_session(
                format!("codey:test:{agent}:{}", uuid::Uuid::new_v4()),
                SessionOptions {
                    agent,
                    cwd: Some(dir),
                    model: None,
                    effort: None,
                    access: "read_only".into(),
                    resume: None,
                    extra_args,
                    ephemeral,
                },
            )
            .await?;
        let mut events = match local.subscribe(meta.id.clone()).await {
            Ok(events) => events,
            Err(err) => {
                local.close(meta.id);
                return Err(err);
            }
        };
        let turn = uuid::Uuid::new_v4().to_string();
        let sent = local.prompt(&meta.id, &turn, TEST_PROMPT.into(), "queue").await;
        let answer = match sent {
            Err(err) => Err(err),
            Ok(()) => tokio::time::timeout(Duration::from_secs(60), async {
                let mut text = String::new();
                while let Some(event) = events.next().await {
                    match event {
                        AgentEvent::TextDelta { text: delta, .. } => text.push_str(&delta),
                        AgentEvent::TurnEnded { outcome, error, .. } => {
                            return match outcome.as_str() {
                                "completed" => Ok(text),
                                _ => Err(anyhow!("{}", error.unwrap_or(outcome))),
                            };
                        }
                        AgentEvent::Error { message } => return Err(anyhow!("{message}")),
                        _ => {}
                    }
                }
                Err(anyhow!("the agent stopped before answering"))
            })
            .await
            .unwrap_or_else(|_| Err(anyhow!("no answer within 60 seconds"))),
        };
        local.close(meta.id.clone());
        let text = answer?;
        if !text.contains(TEST_ANSWER) {
            let shown: String = text.trim().chars().take(200).collect();
            bail!("unexpected answer: {shown}");
        }
        Ok(started.elapsed())
    })
}

/// Run one short connection test with `agent` on `machine` (`None` = this device).
pub fn test_agent_on(
    machine: Option<String>,
    agent: String,
    extra_args: Vec<String>,
) -> impl Future<Output = Result<Duration>> + Send + 'static {
    spawn(async move {
        let Some(machine) = machine else {
            return test_agent(agent, extra_args).await;
        };
        let reply = backend_for(Some(&machine), crate::sync::SERVICE)
            .call(
                "agents.test",
                json!({ "agent": agent, "extra_args": extra_args }),
            )
            .await?;
        let ms = reply["elapsed_ms"].as_u64().unwrap_or(0);
        Ok(Duration::from_millis(ms))
    })
}

