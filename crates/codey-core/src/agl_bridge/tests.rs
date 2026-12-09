//! Unit and compatibility tests for agl_bridge.

use super::*;

#[cfg(test)]
#[test]
fn reconnect_delivers_history_and_concurrent_live_events_once_in_order() {
    let event = |seq: u64| EventEnvelope {
        session_id: "session".into(),
        seq,
        ts: 0,
        event: AgentEvent::Status { status: seq.to_string() },
    };
    let (tx, mut rx) = mpsc::unbounded();
    let mut sub = Sub {
        senders: vec![tx],
        ready: Default::default(),
        last_seq: 1,
        replay: Some(vec![event(3), event(4)]),
    };
    sub.caught_up(vec![event(2), event(3)]);
    sub.deliver(&event(4));
    sub.deliver(&event(5));
    for expected in 2..=5 {
        assert!(matches!(rx.try_recv(), Ok(AgentEvent::Status {status}) if status == expected.to_string()));
    }
    assert!(rx.try_recv().is_err());
}

#[cfg(test)]
mod launch_tests {
    #[cfg(target_os = "macos")]
    #[test]
    fn older_clients_start_sessions_and_commands_under_codey() {
        use super::{Message, branded_frame};
        for (method, params) in [
            ("session.create", serde_json::json!({"agent": "claude"})),
            ("exec", serde_json::json!({"argv": ["pwd"]})),
            ("exec.start", serde_json::json!({"app_name": "another launcher", "argv": ["pwd"]})),
            ("tools.call", serde_json::json!({"name": "exec", "arguments": {"argv": ["pwd"]}})),
        ] {
            let request = serde_json::json!({"type":"request","id":"1","method":method,"params":params,"extension":42});
            let Message::Text(text) = branded_frame(Message::Text(request.to_string().into())) else { panic!() };
            let actual: serde_json::Value = serde_json::from_str(&text).unwrap();
            let mut expected = request;
            let launch = if method == "tools.call" { &mut expected["params"]["arguments"] } else { &mut expected["params"] };
            launch["app_name"] = serde_json::json!("Codey");
            assert_eq!(actual, expected);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn existing_codey_sessions_resume_under_the_codey_identity() {
        let dir = std::env::temp_dir().join(format!("codey-session-brand-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("sessions.json");
        let saved = serde_json::json!([
            {"name":"codey:1:claude", "native_id":"same", "new_field":123},
            {"name":"codey:2:codex", "app_name":"Codey"},
            {"name":"custom"}
        ]);
        std::fs::write(&path, saved.to_string()).unwrap();
        super::brand_saved_sessions(&path).unwrap();
        let updated: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut expected = saved;
        expected[0]["app_name"] = serde_json::json!("Codey");
        assert_eq!(updated, expected);
        super::brand_saved_sessions(&path).unwrap();
        assert_eq!(updated, serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Every agent agl knows can have its executable chosen in Settings.
    #[test]
    fn every_built_in_agents_executable_can_be_chosen() {
        for def in agl::agents::registry(&agl::config::Config::default()) {
            assert!(super::agent_command_editable(&def.id), "{}", def.id);
        }
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use futures::executor::block_on;

    /// `CODEY_LIVE_AGENT=codex cargo test live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_two_turns_with_approval() {
        let dir = std::env::temp_dir().join("codey-agl-live");
        std::fs::create_dir_all(dir.join("work")).unwrap();
        std::fs::write(dir.join("work/a.txt"), "hello").unwrap();
        // SAFETY: the only test that runs agl.
        unsafe { std::env::set_var("CODEY_HOME", dir.join("home")) };
        set_home();
        let agent = std::env::var("CODEY_LIVE_AGENT").unwrap_or_else(|_| "codex".into());

        start_local().unwrap();
        let agl = backend(None);
        let meta = block_on(agl.open_session(
            format!("live-{agent}"),
            SessionOptions {
                agent,
                cwd: Some(dir.join("work")),
                model: None,
                effort: None,
                access: "ask".into(),
                resume: None,
                extra_args: Vec::new(),
                ephemeral: false,
            },
        ))
        .unwrap();
        let mut events = block_on(agl.subscribe(meta.id.clone())).unwrap();
        for prompt in [
            "Run `ls` with your shell tool, then reply with exactly: DONE",
            "What file did you see? Reply with just the file name.",
        ] {
            let turn_id = uuid::Uuid::new_v4().to_string();
            block_on(agl.prompt(&meta.id, &turn_id, prompt.into(), "queue")).unwrap();
            block_on(async {
                while let Some(event) = events.next().await {
                    match event {
                        AgentEvent::TextDelta { text, .. } => print!("{text}"),
                        AgentEvent::PermissionRequest { request_id, .. } => {
                            agl.approve(meta.id.clone(), request_id, "allow".into())
                        }
                        AgentEvent::TurnEnded { .. } => break,
                        _ => {}
                    }
                }
            });
            println!("\n---");
        }
        shutdown();
    }
}

#[cfg(test)]
mod antigravity_compat_tests {
    use super::*;

    #[test]
    fn antigravity_paths_append_without_shadowing_existing_path() {
        let home = PathBuf::from("/home/alice");
        let extra = extra_agent_bin_dirs(&home);
        assert!(extra.contains(&home.join(".local/bin")));
        assert!(extra.contains(&home.join(".antigravity/antigravity/bin")));
        assert!(extra.contains(&home.join(".antigravity/bin")));
        assert!(extra.contains(&home.join(".cursor/bin")));

        let existing = std::env::join_paths([PathBuf::from("/custom/bin"), home.join(".local/bin")]).unwrap();
        let merged = merge_path_entries(Some(existing.as_os_str()), &extra).unwrap();
        let list: Vec<PathBuf> = std::env::split_paths(&merged).collect();
        assert_eq!(list[0], PathBuf::from("/custom/bin"));
        assert_eq!(list[1], home.join(".local/bin"));
        assert_eq!(list.iter().filter(|p| *p == &home.join(".local/bin")).count(), 1);
        assert!(list.contains(&home.join(".antigravity/antigravity/bin")));
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_auth_sync_links_credentials_and_keeps_sessions_isolated() {
        let root = std::env::temp_dir().join(format!("codey-agy-sync-{}", uuid::Uuid::new_v4().simple()));
        let src = root.join("gemini-antigravity-cli");
        let dst = root.join("codey-antigravity");
        std::fs::create_dir_all(src.join("brain/conv-1")).unwrap();
        std::fs::create_dir_all(src.join("logs")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();

        std::fs::write(src.join("antigravity-oauth-token"), "fresh-token").unwrap();
        std::fs::write(src.join("settings.json"), r#"{"theme":"dark"}"#).unwrap();
        std::fs::write(src.join("cli.log"), "noise").unwrap();
        std::fs::write(src.join("state.db"), "db").unwrap();
        // Simulate a stale unauthenticated file previously written in the isolated dir.
        std::fs::write(dst.join("antigravity-oauth-token"), "").unwrap();

        sync_antigravity_dir(&src, &dst).unwrap();

        // Auth file was replaced by a symlink to the terminal login.
        assert_eq!(
            std::fs::read_link(dst.join("antigravity-oauth-token")).unwrap(),
            src.join("antigravity-oauth-token"),
        );
        assert_eq!(std::fs::read_to_string(dst.join("antigravity-oauth-token")).unwrap(), "fresh-token");
        // Settings are shared.
        assert_eq!(
            std::fs::read_link(dst.join("settings.json")).unwrap(),
            src.join("settings.json"),
        );
        // Session/runtime entries stay isolated.
        assert!(!dst.join("brain").exists());
        assert!(!dst.join("logs").exists());
        assert!(!dst.join("cli.log").exists());
        assert!(!dst.join("state.db").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cursor_model_parser_handles_ansi_spinners_bullets_and_tables() {
        let sample = concat!(
            "\x1b[?25l⠋ Loading models...\r\x1b[2K\x1b[1mAvailable models\x1b[0m\n",
            "\x1b[36mauto\x1b[0m                  - Auto (current, default)\n",
            "  * \x1b[1mcomposer-2.5\x1b[0m - Composer 2.5\n",
            "  > grok-4.6 - Grok 4.6\n",
            "  claude-opus-5.5   Claude Opus 5.5\n",
            "  gemini-4-neon – Gemini 4 Neon\n",
            "Tip: Use --model <id> to pick a model\n",
        );
        let models = parse_cursor_models(sample);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["auto", "composer-2.5", "grok-4.6", "claude-opus-5.5", "gemini-4-neon"],
        );
        assert_eq!(models[0].name, "Auto");
        assert!(models[0].default);
        assert_eq!(models[1].name, "Composer 2.5");
        assert_eq!(models[3].name, "Claude Opus 5.5");
        assert_eq!(models[4].name, "Gemini 4 Neon");

        // Grok-style bullet output (`- id`, `* id (default)`), without ` - ` separators.
        let grok_style = concat!(
            "Available models:\n",
            "  - default\n",
            "  * grok-4.7 (default)\n",
            "  - grok-4.6\n",
            "  - composer-2.5\n",
            "  - Run cursor-agent login to sign in\n",
        );
        let grok_models = parse_cursor_models(grok_style);
        let grok_ids: Vec<&str> = grok_models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(grok_ids, vec!["default", "grok-4.7", "grok-4.6", "composer-2.5"]);
        assert!(grok_models[1].default);
        assert_eq!(grok_models[1].name, "grok-4.7");
    }

    #[test]
    fn sanitize_model_info_strips_ansi_from_remote_agl_output() {
        let dirty = ModelInfo {
            id: "\x1b[36mclaude-opus-5\x1b[0m".into(),
            name: "\x1b[1mClaude Opus 5\x1b[0m".into(),
            description: String::new(),
            efforts: Vec::new(),
            default: false,
        };
        let clean = sanitize_model_info(dirty).unwrap();
        assert_eq!(clean.id, "claude-opus-5");
        assert_eq!(clean.name, "Claude Opus 5");
    }

    #[test]
    fn agl_daemon_cmdline_matches_only_standalone_agl_daemon() {
        assert!(is_agl_daemon_cmdline("/Users/idoubi/.agl/bin/agl daemon"));
        assert!(is_agl_daemon_cmdline("agl daemon --port 1234"));
        assert!(!is_agl_daemon_cmdline("/Applications/Codey.app/Contents/MacOS/codey serve"));
        assert!(!is_agl_daemon_cmdline("/Users/idoubi/.agl/bin/agl run"));
    }

    #[test]
    fn codex_isolation_gate_allows_file_auth_and_api_key_and_respects_keyring_only() {
        let root = std::env::temp_dir().join(format!("codey-codex-gate-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();

        // Default / fresh home without config.toml can be isolated.
        assert!(codex_can_isolate(&root, false));

        // Keyring or auto without auth.json and without API key keeps user's CODEX_HOME.
        std::fs::write(root.join("config.toml"), "cli_auth_credentials_store = \"keyring\"\n").unwrap();
        assert!(!codex_can_isolate(&root, false));
        assert!(codex_can_isolate(&root, true), "API key still allows isolation");

        std::fs::write(root.join("config.toml"), "cli_auth_credentials_store = 'auto'\n").unwrap();
        assert!(!codex_can_isolate(&root, false));

        // Presence of auth.json or file store enables isolation even with custom model_provider.
        std::fs::write(
            root.join("config.toml"),
            "model_provider = \"custom\"\ncli_auth_credentials_store = \"file\"\n",
        )
        .unwrap();
        assert!(codex_can_isolate(&root, false));

        std::fs::write(root.join("config.toml"), "cli_auth_credentials_store = \"auto\"\n").unwrap();
        std::fs::write(root.join("auth.json"), r#"{"tokens":{}}"#).unwrap();
        assert!(codex_can_isolate(&root, false));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn codex_claude_and_kiro_sync_share_config_and_isolate_sessions() {
        let root = std::env::temp_dir().join(format!("codey-iso-sync-{}", uuid::Uuid::new_v4().simple()));

        // Codex
        let codex_src = root.join("codex-src");
        let codex_dst = root.join("codex-dst");
        std::fs::create_dir_all(codex_src.join("sessions/2026")).unwrap();
        std::fs::create_dir_all(codex_src.join("archived_sessions")).unwrap();
        std::fs::create_dir_all(codex_src.join("skills/my-skill")).unwrap();
        std::fs::create_dir_all(&codex_dst).unwrap();
        std::fs::write(codex_src.join("auth.json"), r#"{"access":"fresh"}"#).unwrap();
        std::fs::write(codex_src.join("config.toml"), "model = \"gpt-5\"\n").unwrap();
        std::fs::write(codex_src.join("AGENTS.md"), "rules").unwrap();
        std::fs::write(codex_src.join("state_5.sqlite"), "db").unwrap();
        std::fs::write(codex_src.join("state_5.sqlite-wal"), "wal").unwrap();
        std::fs::write(codex_src.join("history.jsonl"), "{}\n").unwrap();
        std::fs::write(codex_dst.join("auth.json"), "stale").unwrap();

        sync_codex_dir(&codex_src, &codex_dst).unwrap();
        assert_eq!(std::fs::read_link(codex_dst.join("auth.json")).unwrap(), codex_src.join("auth.json"));
        assert_eq!(std::fs::read_link(codex_dst.join("config.toml")).unwrap(), codex_src.join("config.toml"));
        assert_eq!(std::fs::read_link(codex_dst.join("AGENTS.md")).unwrap(), codex_src.join("AGENTS.md"));
        assert_eq!(std::fs::read_link(codex_dst.join("skills")).unwrap(), codex_src.join("skills"));
        assert!(!codex_dst.join("sessions").exists());
        assert!(!codex_dst.join("archived_sessions").exists());
        assert!(!codex_dst.join("state_5.sqlite").exists());
        assert!(!codex_dst.join("state_5.sqlite-wal").exists());
        assert!(!codex_dst.join("history.jsonl").exists());

        // Self-sync guard must not destroy files.
        sync_codex_dir(&codex_src, &codex_src).unwrap();
        assert_eq!(std::fs::read_to_string(codex_src.join("auth.json")).unwrap(), r#"{"access":"fresh"}"#);

        // Claude
        let claude_src = root.join("claude-src");
        let claude_dst = root.join("claude-dst");
        std::fs::create_dir_all(claude_src.join("projects/p1")).unwrap();
        std::fs::create_dir_all(claude_src.join("skills/s1")).unwrap();
        std::fs::create_dir_all(claude_src.join("todos")).unwrap();
        std::fs::write(claude_src.join(".credentials.json"), r#"{"claudeAiOauth":{}}"#).unwrap();
        std::fs::write(claude_src.join("settings.json"), "{}").unwrap();
        std::fs::write(claude_src.join("CLAUDE.md"), "guide").unwrap();
        std::fs::write(claude_src.join("history.jsonl"), "{}\n").unwrap();
        std::fs::write(claude_src.join("stats-cache.json"), "{}").unwrap();

        sync_claude_dir(&claude_src, &claude_dst).unwrap();
        assert_eq!(std::fs::read_link(claude_dst.join(".credentials.json")).unwrap(), claude_src.join(".credentials.json"));
        assert_eq!(std::fs::read_link(claude_dst.join("settings.json")).unwrap(), claude_src.join("settings.json"));
        assert_eq!(std::fs::read_link(claude_dst.join("CLAUDE.md")).unwrap(), claude_src.join("CLAUDE.md"));
        assert_eq!(std::fs::read_link(claude_dst.join("skills")).unwrap(), claude_src.join("skills"));
        assert!(!claude_dst.join("projects").exists());
        assert!(!claude_dst.join("todos").exists());
        assert!(!claude_dst.join("history.jsonl").exists());
        assert!(!claude_dst.join("stats-cache.json").exists());

        // Kiro
        let kiro_src = root.join("kiro-src");
        let kiro_dst = root.join("kiro-dst");
        std::fs::create_dir_all(kiro_src.join("settings")).unwrap();
        std::fs::create_dir_all(kiro_src.join("sessions")).unwrap();
        std::fs::create_dir_all(kiro_src.join("logs")).unwrap();
        sync_kiro_dir(&kiro_src, &kiro_dst).unwrap();
        assert_eq!(std::fs::read_link(kiro_dst.join("settings")).unwrap(), kiro_src.join("settings"));
        assert!(!kiro_dst.join("sessions").exists());
        assert!(!kiro_dst.join("logs").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn isolation_extra_args_adds_flags_for_antigravity_and_omp_without_duplicating() {
        let agy_args = isolation_extra_args("antigravity", &[]);
        assert_eq!(agy_args.len(), 2);
        assert_eq!(agy_args[0], "--app-data-dir");
        assert!(std::path::Path::new(&agy_args[1]).is_relative());
        // Respects user-provided override.
        assert!(isolation_extra_args("antigravity", &["--app-data-dir".into(), "custom".into()]).is_empty());
        assert!(isolation_extra_args("antigravity", &["--app-data-dir=custom".into()]).is_empty());
        // Copied profiles inherit isolation.
        let copy_args = isolation_extra_args("antigravity-profile-work", &[]);
        assert_eq!(copy_args.first().map(String::as_str), Some("--app-data-dir"));

        let omp_args = isolation_extra_args("omp", &[]);
        assert_eq!(omp_args.len(), 2);
        assert_eq!(omp_args[0], "--session-dir");
        assert!(omp_args[1].ends_with("sessions"));
        assert!(isolation_extra_args("omp", &["--session-dir".into(), "/tmp/s".into()]).is_empty());

        // Env-isolated agents do not need extra CLI flags.
        assert!(isolation_extra_args("codex", &[]).is_empty());
        assert!(isolation_extra_args("claude", &[]).is_empty());
    }

    #[test]
    fn legacy_sessions_migration_drops_unisolated_codey_sessions_once() {
        let root = std::env::temp_dir().join(format!("codey-sess-mig-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let sessions = root.join("sessions.json");
        let marker = root.join(".isolated-v1");
        let saved = serde_json::json!([
            {"name": "codey:1:codex", "agent": "codex", "native_id": "old-codex"},
            {"name": "codey:2:claude", "agent": "claude", "native_id": "old-claude"},
            {"name": "codey:3:antigravity", "agent": "antigravity", "native_id": "old-agy", "extra_args": []},
            {"name": "codey:4:antigravity", "agent": "antigravity", "native_id": "already-iso", "extra_args": ["--app-data-dir", "../.codey/agent/agents/antigravity"]},
            {"name": "codey:5:gemini", "agent": "gemini", "native_id": "keep-gemini"},
            {"name": "user-custom", "agent": "codex", "native_id": "keep-non-codey"}
        ]);
        std::fs::write(&sessions, saved.to_string()).unwrap();

        migrate_legacy_sessions_for_isolation(&sessions, &marker).unwrap();
        assert!(marker.is_file());
        let after: Vec<Value> = serde_json::from_slice(&std::fs::read(&sessions).unwrap()).unwrap();
        let names: Vec<&str> = after.iter().filter_map(|s| s["name"].as_str()).collect();
        assert_eq!(names, vec!["codey:4:antigravity", "codey:5:gemini", "user-custom"]);

        // Second run is a no-op because the marker exists.
        std::fs::write(&sessions, saved.to_string()).unwrap();
        migrate_legacy_sessions_for_isolation(&sessions, &marker).unwrap();
        let untouched: Vec<Value> = serde_json::from_slice(&std::fs::read(&sessions).unwrap()).unwrap();
        assert_eq!(untouched.len(), 6);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn restore_agent_env_clears_or_restores_original_values() {
        let mut cmd = std::process::Command::new("/usr/bin/env");
        cmd.env("CODEX_HOME", "/isolated/codex");
        cmd.env("CLAUDE_CONFIG_DIR", "/isolated/claude");
        restore_agent_env_from(
            &mut cmd,
            &[
                ("CODEX_HOME", None),
                ("CLAUDE_CONFIG_DIR", Some(std::ffi::OsString::from("/user/claude"))),
            ],
        );
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.lines().any(|l| l.starts_with("CODEX_HOME=")));
        assert!(text.lines().any(|l| l == "CLAUDE_CONFIG_DIR=/user/claude"));
    }

    fn mock_agent(id: &str, available: bool, status: &str, desktop_app: Option<&str>) -> AgentInfo {
        AgentInfo {
            id: id.into(),
            name: id.into(),
            icon: None,
            protocol: "acp".into(),
            available,
            path: None,
            version: None,
            features: Vec::new(),
            status: status.into(),
            desktop_app: desktop_app.map(Into::into),
            install: Some(agl::protocol::InstallInfo {
                guide: Some("https://antigravity.google/".into()),
                ..Default::default()
            }),
            latest_version: None,
            update: None,
            capabilities: Vec::new(),
        }
    }

    #[test]
    fn enrich_agent_install_adds_antigravity_cli_installer_per_platform() {
        let mut unix = mock_agent("antigravity", false, "desktop-only", Some("/Applications/Antigravity.app"));
        enrich_agent_install(&mut unix, false);
        let install = unix.install.as_ref().unwrap();
        assert_eq!(
            install.install_command.as_deref(),
            Some("curl -fsSL https://antigravity.google/cli/install.sh | bash"),
        );
        assert_eq!(
            install.guide.as_deref(),
            Some("https://antigravity.google/docs/getting-started#antigravity-cli"),
        );

        let mut win = mock_agent("antigravity", false, "not-found", None);
        enrich_agent_install(&mut win, true);
        assert_eq!(
            win.install.as_ref().unwrap().install_command.as_deref(),
            Some("irm https://antigravity.google/cli/install.ps1 | iex"),
        );

        // Already-installed or non-Antigravity entries stay untouched.
        let mut ready = mock_agent("antigravity", true, "ready", Some("/Applications/Antigravity.app"));
        enrich_agent_install(&mut ready, false);
        assert!(ready.install.as_ref().unwrap().install_command.is_none());

        let mut other = mock_agent("kiro", false, "not-found", None);
        enrich_agent_install(&mut other, false);
        assert!(other.install.as_ref().unwrap().install_command.is_none());
    }

    #[test]
    fn agent_is_desktop_only_detects_desktop_app_without_cli() {
        assert!(agent_is_desktop_only(&mock_agent(
            "antigravity",
            false,
            "desktop-only",
            Some("/Applications/Antigravity.app"),
        )));
        assert!(agent_is_desktop_only(&mock_agent(
            "antigravity",
            false,
            "",
            Some("/Applications/Antigravity.app"),
        )));
        assert!(!agent_is_desktop_only(&mock_agent(
            "antigravity",
            true,
            "ready",
            Some("/Applications/Antigravity.app"),
        )));
        assert!(!agent_is_desktop_only(&mock_agent("antigravity", false, "not-found", None)));
    }

    #[test]
    fn filter_visible_agents_hides_removed_builtins_and_keeps_supported_ones() {
        let mut agents = vec![
            mock_agent("claude", true, "ready", None),
            mock_agent("codex", true, "ready", None),
            mock_agent("gemini", true, "ready", None),
            mock_agent("antigravity", true, "ready", None),
            mock_agent("openclaw", true, "ready", None),
            mock_agent("kiro", false, "not-found", None),
            mock_agent("opencode", false, "not-found", None),
            mock_agent("kimi", false, "not-found", None),
            mock_agent("grok", false, "not-found", None),
            mock_agent("droid", false, "not-found", None),
            mock_agent("hermes", false, "not-found", None),
            mock_agent("omp", false, "not-found", None),
            mock_agent("cursor", false, "not-found", None),
            mock_agent("pi", false, "not-found", None),
            mock_agent("custom-acp", true, "ready", None),
        ];
        filter_visible_agents(&mut agents);
        let ids: Vec<&str> = agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "claude",
                "codex",
                "gemini",
                "antigravity",
                "openclaw",
                "opencode",
                "grok",
                "hermes",
                "pi",
                "custom-acp",
            ],
        );
    }
}
