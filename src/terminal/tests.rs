//! Terminal view, remote error handling, shell quoting, and keystroke encoding tests.

#[cfg(all(test, unix))]
mod remote_tests {
    use super::super::*;

    fn screen(term: &FairMutex<Term<Listener>>) -> String {
        let term = term.lock();
        let mut text = String::new();
        for indexed in term.renderable_content().display_iter {
            if indexed.point.column.0 == 0 {
                text.push('\n');
            }
            text.push(indexed.cell.c);
        }
        text
    }

    /// The view's side of a remote shell, against this machine's shell
    /// service: what is typed runs there and what it prints shows here.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_remote_shell_draws_into_the_terminal() {
        let cwd = std::env::temp_dir().canonicalize().unwrap();
        let size = TermSize { columns: 100, lines: 30, cell_width: px(8.), cell_height: px(16.) };
        let (tx, mut events) = mpsc::unbounded();
        let listener = Listener::new(tx);
        let wakeup_pending = listener.wakeup_pending.clone();
        let term = Arc::new(FairMutex::new(Term::new(term::Config::default(), &size, listener.clone())));
        let (to_remote, from_view) = tokio::sync::mpsc::unbounded_channel();
        let connect = async {
            let url = crate::pty_host::server_url().await?;
            let (ws, _) = tokio_tungstenite::connect_async(url.as_str()).await?;
            anyhow::Ok(Box::new(ws) as crate::remote::Ws)
        };
        let task = tokio::spawn(run_remote(
            connect,
            "mini".into(),
            std::future::ready(Ok(Some(cwd.clone()))),
            None,
            None,
            size,
            term.clone(),
            listener,
            None,
            from_view,
        ));

        to_remote.send(RemoteMsg::Resize { cols: 100, rows: 30 }).unwrap();
        to_remote.send(RemoteMsg::Input(b"pwd; echo remote-$((40+2))\r".to_vec())).unwrap();
        let drawn = async {
            while !screen(&term).contains("remote-42") {
                events.next().await.expect("the shell is still there");
                wakeup_pending.store(false, std::sync::atomic::Ordering::Release);
            }
            let contents = screen(&term);
            assert!(contents.contains(cwd.to_str().unwrap()), "{contents}");
            to_remote.send(RemoteMsg::Input(b"exit\r".to_vec())).unwrap();
            while !matches!(events.next().await, Some(TermEvent::Exit)) {}
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), drawn).await.expect("the shell answers in time");
        task.await.unwrap();
    }

    /// A device that cannot be reached says so in the terminal.
    #[tokio::test]
    async fn a_refused_connection_is_explained() {
        let size = TermSize { columns: 100, lines: 30, cell_width: px(8.), cell_height: px(16.) };
        let (tx, mut events) = mpsc::unbounded();
        let listener = Listener::new(tx);
        let term = Arc::new(FairMutex::new(Term::new(term::Config::default(), &size, listener.clone())));
        let (_to_remote, from_view) = tokio::sync::mpsc::unbounded_channel();
        let connect = async { Err(anyhow::anyhow!("unknown service 'codey.pty'")) };
        run_remote(
            connect,
            "mini".into(),
            std::future::ready(Ok(None)),
            None,
            None,
            size,
            term.clone(),
            listener,
            None,
            from_view,
        )
        .await;
        let mut exited = false;
        while let Ok(event) = events.try_recv() {
            exited |= matches!(event, TermEvent::Exit);
        }
        assert!(exited);
        let text = screen(&term);
        assert!(text.contains("mini") && text.contains("unknown service"), "{text}");
        assert!(text.contains("Update Codey"), "{text}");
    }

    /// When a remote mux WebSocket goes half-open (stops replying without
    /// closing), keepalive probing tears it down, signals `reconnecting`,
    /// auto-reconnects, and resumes delivering input.
    #[tokio::test(flavor = "multi_thread")]
    async fn mux_reconnects_automatically_when_remote_socket_goes_half_open() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use super::super::remote::{RemoteKeepalive, run_mux_with_connector};

        let size = TermSize { columns: 80, lines: 24, cell_width: px(8.), cell_height: px(16.) };
        let (tx, mut events) = mpsc::unbounded();
        let (meta_tx, _meta_rx) = mpsc::unbounded();
        let (reconnecting_tx, mut reconnecting_rx) = mpsc::unbounded();
        let listener = Listener::new(tx);
        let wakeup_pending = listener.wakeup_pending.clone();
        let term = Arc::new(FairMutex::new(Term::new(term::Config::default(), &size, listener.clone())));
        let (to_remote, from_view) = tokio::sync::mpsc::unbounded_channel();

        let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let attempts = Arc::new(AtomicUsize::new(0));
        let hold_dead_server = Arc::new(tokio::sync::Mutex::new(Vec::new()));

        let keepalive = RemoteKeepalive {
            ping_interval: Duration::from_millis(60),
            input_probe_after: Duration::from_millis(30),
            pong_timeout: Duration::from_millis(80),
            idle_timeout: Duration::from_millis(250),
            write_timeout: Duration::from_secs(2),
            connect_timeout: Duration::from_secs(2),
        };

        let attempts_c = attempts.clone();
        let hold_c = hold_dead_server.clone();
        let input_tx_c = input_tx.clone();
        let task = tokio::spawn(run_mux_with_connector(
            Some("mini".into()),
            "mini".into(),
            "sess-half-open".into(),
            None,
            false,
            size,
            term.clone(),
            listener,
            meta_tx,
            reconnecting_tx,
            from_view,
            keepalive,
            move || {
                let attempt = attempts_c.fetch_add(1, Ordering::SeqCst);
                let hold = hold_c.clone();
                let input_tx = input_tx_c.clone();
                async move {
                    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
                    let (server_res, client_res) = tokio::join!(
                        tokio_tungstenite::accept_async(server_io),
                        tokio_tungstenite::client_async("ws://mini/codey.pty", client_io),
                    );
                    let mut server_ws = server_res?;
                    let (client_ws, _) = client_res?;

                    if attempt == 0 {
                        // First leg: answer attach + initial output, then go completely silent
                        // without closing (simulating a half-open NAT/relay socket).
                        tokio::spawn(async move {
                            let _ = server_ws.next().await;
                            let _ = server_ws
                                .send(Message::Text(r#"{"ok":true,"reattached":false,"exited":false}"#.into()))
                                .await;
                            let _ = server_ws
                                .send(Message::Binary(b"before-freeze\r\n".to_vec().into()))
                                .await;
                            // Keep server handle alive without polling so no Close or Pong is ever sent.
                            hold.lock().await.push(server_ws);
                        });
                    } else {
                        // Second leg: healthy server that replies Pong to Ping and echoes binary input.
                        tokio::spawn(async move {
                            let _ = server_ws.next().await;
                            let _ = server_ws
                                .send(Message::Text(r#"{"ok":true,"reattached":true,"exited":false}"#.into()))
                                .await;
                            let _ = server_ws
                                .send(Message::Binary(b"after-reconnect\r\n".to_vec().into()))
                                .await;
                            while let Some(Ok(msg)) = server_ws.next().await {
                                match msg {
                                    Message::Binary(bytes) => {
                                        let _ = input_tx.send(bytes.to_vec());
                                        let _ = server_ws.send(Message::Binary(bytes)).await;
                                    }
                                    Message::Ping(data) => {
                                        let _ = server_ws.send(Message::Pong(data)).await;
                                    }
                                    Message::Close(_) => break,
                                    _ => {}
                                }
                            }
                        });
                    }

                    Ok(Box::new(client_ws) as crate::remote::Ws)
                }
            },
        ));

        to_remote.send(RemoteMsg::Resize { cols: 80, rows: 24 }).unwrap();

        let flow = async {
            while !screen(&term).contains("before-freeze") {
                events.next().await.expect("initial output arrives");
                wakeup_pending.store(false, Ordering::Release);
            }
            // Wait for keepalive to detect the half-open socket and reconnect.
            let mut saw_reconnecting_true = false;
            let mut saw_reconnecting_false = false;
            while !saw_reconnecting_false {
                if let Some(state) = reconnecting_rx.next().await {
                    if state {
                        saw_reconnecting_true = true;
                    } else if saw_reconnecting_true {
                        saw_reconnecting_false = true;
                    }
                }
            }
            wakeup_pending.store(false, Ordering::Release);
            while !screen(&term).contains("after-reconnect") {
                events.next().await.expect("reconnected output arrives");
                wakeup_pending.store(false, Ordering::Release);
            }
            // Input after reconnect must reach the remote PTY immediately.
            to_remote.send(RemoteMsg::Input(b"alive-input".to_vec())).unwrap();
            let got = input_rx.recv().await.expect("remote receives post-reconnect input");
            assert_eq!(got, b"alive-input");
        };

        tokio::time::timeout(Duration::from_secs(10), flow)
            .await
            .expect("half-open remote mux socket recovers automatically");

        drop(to_remote);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wait_for_reconnect_wakes_early_on_user_input() {
        use std::time::{Duration, Instant};

        use super::super::remote::wait_for_reconnect;

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut cols = 80;
        let mut rows = 24;
        let mut measured = true;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(450)).await;
            let _ = tx.send(RemoteMsg::Input(b"x".to_vec()));
        });
        let started = Instant::now();
        let woke = wait_for_reconnect(&mut rx, &mut cols, &mut rows, &mut measured, 5_000).await;
        assert_eq!(woke, Some(true));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}

#[cfg(test)]
mod shell_command_tests {
    use std::path::PathBuf;

    use alacritty_terminal::{
        Term,
        event::VoidListener,
        grid::Dimensions as _,
        index::{Column, Line, Point as GridPoint},
        term::{self, TermMode},
        vte::ansi::Processor,
    };
    use gpui_kit::{Keystroke, Modifiers, px};

    use super::super::input::{
        ScrollAction, accumulate_scroll_steps, detect_link_in_term, encode_mouse_report,
        find_url_at_byte, format_pasted_paths, keystroke_to_bytes, resolve_scroll_action,
        utf16_to_utf8_offset, utf8_to_utf16_offset,
    };
    use super::super::remote::{
        InitialResize, ReplayPlan, apply_replay, parse_replay_plan, wait_initial_resize,
    };
    use super::super::{RemoteMsg, TermSize, shell_command_for};

    #[cfg(not(windows))]
    #[test]
    fn quotes_the_program_and_sets_env() {
        let env = vec![("API_KEY".to_string(), "it's".to_string())];
        assert_eq!(
            shell_command_for(None, "/opt/my agent/codex", &["login"], &env),
            r"API_KEY='it'\''s' '/opt/my agent/codex' login"
        );
        assert_eq!(shell_command_for(None, "/usr/bin/agy", &[], &[]), "'/usr/bin/agy'");
    }

    #[test]
    fn shell_command_for_quotes_posix_and_windows_remote_paths() {
        let posix = shell_command_for(
            Some("mini"),
            "/usr/local/bin/kiro-cli",
            &["login"],
            &[("FOO".into(), "a'b".into())],
        );
        assert_eq!(posix, r#"FOO='a'\''b' '/usr/local/bin/kiro-cli' login"#);

        let win = shell_command_for(
            Some("winbox"),
            r"C:\Users\u\AppData\Roaming\npm\codex.cmd",
            &["login"],
            &[("FOO".into(), "bar".into())],
        );
        assert_eq!(win, r"$env:FOO='bar'; & 'C:\Users\u\AppData\Roaming\npm\codex.cmd' login");
    }

    #[test]
    fn printable_keys_defer_to_ime_while_control_and_special_keys_emit_bytes() {
        let mode = TermMode::empty();
        // Plain printable characters defer to EntityInputHandler (IME).
        assert_eq!(
            keystroke_to_bytes(&Keystroke { key: "a".into(), key_char: Some("a".into()), modifiers: Modifiers::default() }, mode),
            None
        );
        assert_eq!(
            keystroke_to_bytes(&Keystroke { key: "space".into(), key_char: Some(" ".into()), modifiers: Modifiers::default() }, mode),
            None
        );
        // Control / Alt / special keys emit terminal escape sequences directly.
        assert_eq!(
            keystroke_to_bytes(&Keystroke { key: "c".into(), key_char: None, modifiers: Modifiers::control() }, mode),
            Some(vec![0x03])
        );
        assert_eq!(
            keystroke_to_bytes(&Keystroke { key: "v".into(), key_char: None, modifiers: Modifiers::control() }, mode),
            Some(vec![0x16])
        );
        assert_eq!(
            keystroke_to_bytes(&Keystroke { key: "b".into(), key_char: Some("∫".into()), modifiers: Modifiers::alt() }, mode),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            keystroke_to_bytes(&Keystroke { key: "enter".into(), key_char: None, modifiers: Modifiers::default() }, mode),
            Some(b"\r".to_vec())
        );
    }

    #[test]
    fn utf16_offset_conversion_handles_cjk_and_emoji() {
        let text = "你好😀世界";
        // '你'(1) '好'(1) '😀'(2) '世'(1) '界'(1) => total 6 UTF-16 code units
        assert_eq!(utf16_to_utf8_offset(text, 0), 0);
        assert_eq!(utf16_to_utf8_offset(text, 2), "你好".len());
        assert_eq!(utf16_to_utf8_offset(text, 4), "你好😀".len());
        assert_eq!(utf16_to_utf8_offset(text, 99), text.len());
        assert_eq!(utf8_to_utf16_offset(text, "你好😀".len()), 4);
    }

    #[cfg(not(windows))]
    #[test]
    fn pasted_paths_preserve_clean_paths_and_escape_spaces() {
        let clean = vec![PathBuf::from("/Users/idoubi/.codey/images/paste-123.png")];
        assert_eq!(format_pasted_paths(&clean), "/Users/idoubi/.codey/images/paste-123.png ");

        let spaced = vec![
            PathBuf::from("/Users/idoubi/Desktop/My Screen (1).png"),
            PathBuf::from("/tmp/a.jpg"),
        ];
        assert_eq!(
            format_pasted_paths(&spaced),
            r"/Users/idoubi/Desktop/My\ Screen\ \(1\).png /tmp/a.jpg "
        );
    }

    #[test]
    fn keystroke_encoding_covers_cursor_modes_navigation_and_function_keys() {
        let ks = |key: &str, modifiers: Modifiers| Keystroke {
            key: key.into(),
            key_char: None,
            modifiers,
        };
        let normal = TermMode::empty();
        let app_cursor = TermMode::APP_CURSOR;

        assert_eq!(keystroke_to_bytes(&ks("up", Modifiers::default()), normal), Some(b"\x1b[A".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("up", Modifiers::default()), app_cursor), Some(b"\x1bOA".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("down", Modifiers::default()), app_cursor), Some(b"\x1bOB".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("right", Modifiers::default()), normal), Some(b"\x1b[C".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("left", Modifiers::default()), normal), Some(b"\x1b[D".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("backspace", Modifiers::default()), normal), Some(vec![0x7f]));
        assert_eq!(keystroke_to_bytes(&ks("escape", Modifiers::default()), normal), Some(vec![0x1b]));
        assert_eq!(keystroke_to_bytes(&ks("delete", Modifiers::default()), normal), Some(b"\x1b[3~".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("pageup", Modifiers::default()), normal), Some(b"\x1b[5~".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("pagedown", Modifiers::default()), normal), Some(b"\x1b[6~".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("home", Modifiers::default()), normal), Some(b"\x1b[H".to_vec()));
        assert_eq!(keystroke_to_bytes(&ks("end", Modifiers::default()), normal), Some(b"\x1b[F".to_vec()));
    }

    #[test]
    fn default_rgb_covers_ansi_cube_grayscale_and_named_colors() {
        use alacritty_terminal::vte::ansi::{NamedColor, Rgb};
        use super::super::render::default_rgb;

        // 216-color cube corners: index 16 is (0,0,0), index 231 is (255,255,255).
        assert_eq!(default_rgb(16), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(default_rgb(231), Rgb { r: 255, g: 255, b: 255 });
        // 24-step grayscale ramp starts at 8 and increases by 10 per step.
        assert_eq!(default_rgb(232), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(default_rgb(255), Rgb { r: 238, g: 238, b: 238 });
        // Named foreground/background/bright defaults.
        assert_eq!(default_rgb(NamedColor::BrightForeground as usize), Rgb { r: 255, g: 255, b: 255 });
        assert_eq!(default_rgb(NamedColor::DimForeground as usize), Rgb { r: 0x88, g: 0x88, b: 0x88 });
    }

    #[tokio::test]
    async fn wait_initial_resize_receives_resize_and_buffers_early_input() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tx.send(RemoteMsg::Input(b"hi".to_vec())).unwrap();
        tx.send(RemoteMsg::Resize { cols: 132, rows: 42 }).unwrap();
        let mut cols = 80;
        let mut rows = 24;
        let mut pending = Vec::new();
        assert_eq!(
            wait_initial_resize(&mut rx, &mut cols, &mut rows, &mut pending, 150).await,
            InitialResize::Ready { measured: true }
        );
        assert_eq!((cols, rows), (132, 42));
        assert_eq!(pending, vec![b"hi".to_vec()]);
    }

    #[tokio::test]
    async fn wait_initial_resize_settles_transient_frames_and_reports_unmeasured_timeout() {
        // Multi-frame startup: first frame sends 129x45, second frame 10ms later settles to 81x27.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tx.send(RemoteMsg::Resize { cols: 129, rows: 45 }).unwrap();
        let tx2 = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let _ = tx2.send(RemoteMsg::Resize { cols: 81, rows: 27 });
        });

        let mut cols = 80;
        let mut rows = 24;
        let mut pending = Vec::new();
        assert_eq!(
            wait_initial_resize(&mut rx, &mut cols, &mut rows, &mut pending, 200).await,
            InitialResize::Ready { measured: true }
        );
        assert_eq!((cols, rows), (81, 27));

        // No layout measurement before timeout -> reports measured: false so reattach won't clobber PTY size.
        let (_tx_idle, mut rx_idle) = tokio::sync::mpsc::unbounded_channel();
        let mut cols = 80;
        let mut rows = 24;
        assert_eq!(
            wait_initial_resize(&mut rx_idle, &mut cols, &mut rows, &mut pending, 20).await,
            InitialResize::Ready { measured: false }
        );
        assert_eq!((cols, rows), (80, 24));
    }

    #[test]
    fn parse_replay_plan_handles_new_metadata_and_legacy_replies() {
        let legacy = serde_json::json!({ "ok": true, "reattached": true });
        assert_eq!(parse_replay_plan(&legacy), None);

        let empty = serde_json::json!({ "ok": true, "replay_bytes": 0, "replay_cols": 129, "replay_rows": 45 });
        assert_eq!(parse_replay_plan(&empty), None);

        let reply = serde_json::json!({
            "ok": true,
            "replay_bytes": 400,
            "replay_cols": 129,
            "replay_rows": 45,
            "replay_resizes": [[300, 81, 27], [120, 100, 30]]
        });
        assert_eq!(
            parse_replay_plan(&reply),
            Some(ReplayPlan {
                total_bytes: 400,
                initial_size: (129, 45),
                resizes: vec![(120, 100, 30), (300, 81, 27)],
            })
        );
    }

    #[test]
    fn apply_replay_prevents_zsh_prompt_sp_and_inline_tui_corruption_across_width_change() {
        use alacritty_terminal::sync::FairMutex;

        // Live pane is 81x27, while the persisted scrollback was emitted at 129x45.
        let live_size = TermSize { columns: 81, lines: 27, cell_width: px(7.5), cell_height: px(17.) };
        let term = FairMutex::new(Term::new(term::Config::default(), &live_size, VoidListener));
        let mut parser: Processor = Processor::new();

        // Reproduce zsh PROMPT_SP (inverse `%` + 128 spaces + `\r\x1b[J`) followed by an
        // inline TUI (like `agy`) drawing a 129-col box and erasing it via cursor-up (`\x1b[2A\r\x1b[J`).
        let mut replay = Vec::new();
        replay.extend_from_slice(b"\x1b[1m\x1b[7m%\x1b[27m\x1b[1m\x1b[0m");
        replay.extend(std::iter::repeat_n(b' ', 128));
        replay.extend_from_slice(b"\r\x1b[J# prompt\r\n");
        let rule_129: String = std::iter::repeat_n('─', 129).collect();
        replay.extend_from_slice(format!("{rule_129}\r\n> OLD_GHOST\r\n{rule_129}").as_bytes());
        replay.extend_from_slice(b"\x1b[2A\r\x1b[JNEW_CLEAN_FRAME");

        apply_replay(
            &mut parser,
            &term,
            &replay,
            (129, 45),
            &[],
            px(7.5),
            px(17.),
        );

        let t = term.lock();
        assert_eq!(t.columns(), 81);
        assert_eq!(t.screen_lines(), 27);
        let mut screen = String::new();
        for indexed in t.renderable_content().display_iter {
            if indexed.point.column.0 == 0 {
                screen.push('\n');
            }
            screen.push(indexed.cell.c);
        }
        assert!(!screen.contains('%'), "zsh PROMPT_SP `%` leaked onto screen:\n{screen}");
        assert!(!screen.contains("OLD_GHOST"), "inline TUI ghost frame leaked:\n{screen}");
        assert!(screen.contains("NEW_CLEAN_FRAME"), "final TUI frame missing:\n{screen}");
    }

    #[test]
    fn encodes_sgr_x10_and_utf8_mouse_reports() {
        let none = Modifiers::default();
        let ctrl = Modifiers::control();

        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        assert_eq!(
            encode_mouse_report(sgr, 0, 0, 0, true, &none),
            Some(b"\x1b[<0;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_report(sgr, 0, 0, 0, false, &none),
            Some(b"\x1b[<0;1;1m".to_vec())
        );
        assert_eq!(
            encode_mouse_report(sgr, 64, 299, 49, true, &none),
            Some(b"\x1b[<64;300;50M".to_vec())
        );
        assert_eq!(
            encode_mouse_report(sgr, 65, 9, 4, true, &ctrl),
            Some(b"\x1b[<81;10;5M".to_vec())
        );

        let x10 = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            encode_mouse_report(x10, 0, 0, 0, true, &none),
            Some(vec![0x1b, b'[', b'M', 32, 33, 33])
        );
        assert_eq!(
            encode_mouse_report(x10, 0, 0, 0, false, &none),
            Some(vec![0x1b, b'[', b'M', 35, 33, 33])
        );
        assert_eq!(
            encode_mouse_report(x10, 64, 0, 0, true, &none),
            Some(vec![0x1b, b'[', b'M', 96, 33, 33])
        );
        assert_eq!(encode_mouse_report(x10, 0, 223, 0, true, &none), None);

        let utf8 = TermMode::MOUSE_REPORT_CLICK | TermMode::UTF8_MOUSE;
        let report = encode_mouse_report(utf8, 64, 100, 10, true, &none).unwrap();
        assert!(report.starts_with(b"\x1b[M"));
        assert_eq!(encode_mouse_report(utf8, 64, 2015, 0, true, &none), None);
    }

    #[test]
    fn resolves_scroll_for_tui_agents_pagers_and_primary_scrollback() {
        let none = Modifiers::default();
        let shift = Modifiers::shift();

        // Fullscreen TUI agent (Codex, Claude Code fullscreen, OpenCode, Gemini CLI)
        // in alt screen + SGR mouse mode must receive SGR wheel events, NOT arrows.
        let agent_mode = TermMode::ALT_SCREEN
            | TermMode::ALTERNATE_SCROLL
            | TermMode::MOUSE_DRAG
            | TermMode::SGR_MOUSE;
        assert_eq!(
            resolve_scroll_action(agent_mode, 2, 0, (10, 5), &none),
            ScrollAction::Write(b"\x1b[<64;11;6M\x1b[<64;11;6M".to_vec())
        );
        assert_eq!(
            resolve_scroll_action(agent_mode, -1, 0, (10, 5), &none),
            ScrollAction::Write(b"\x1b[<65;11;6M".to_vec())
        );
        assert_eq!(
            resolve_scroll_action(agent_mode, 0, 1, (10, 5), &none),
            ScrollAction::Write(b"\x1b[<66;11;6M".to_vec())
        );
        assert_eq!(
            resolve_scroll_action(agent_mode, 0, -1, (10, 5), &none),
            ScrollAction::Write(b"\x1b[<67;11;6M".to_vec())
        );
        // Holding Shift in alt-screen mouse mode bypasses mouse reporting without
        // falling back to Up/Down arrows.
        assert_eq!(
            resolve_scroll_action(agent_mode, 1, 0, (10, 5), &shift),
            ScrollAction::None
        );

        // Inline TUI with mouse reporting in primary screen: Shift+scroll scrolls
        // the terminal's own scrollback buffer.
        let inline_mouse = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        assert_eq!(
            resolve_scroll_action(inline_mouse, 1, 0, (3, 2), &none),
            ScrollAction::Write(b"\x1b[<64;4;3M".to_vec())
        );
        assert_eq!(
            resolve_scroll_action(inline_mouse, 3, 0, (3, 2), &shift),
            ScrollAction::DisplayDelta(3)
        );

        // Pager like `less` (alt screen + alternate scroll, no mouse mode) gets arrows,
        // respecting APP_CURSOR.
        let pager = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
        assert_eq!(
            resolve_scroll_action(pager, 2, 0, (0, 0), &none),
            ScrollAction::Write(b"\x1b[A\x1b[A".to_vec())
        );
        assert_eq!(
            resolve_scroll_action(pager | TermMode::APP_CURSOR, -1, 0, (0, 0), &none),
            ScrollAction::Write(b"\x1bOB".to_vec())
        );

        // Alt-screen app that explicitly disabled alternate scroll (`?1007l`) and did
        // not request mouse mode must not receive synthesized arrow keys.
        assert_eq!(
            resolve_scroll_action(TermMode::ALT_SCREEN, 1, 0, (0, 0), &none),
            ScrollAction::None
        );

        // Plain shell / inline agent without mouse mode scrolls terminal scrollback.
        assert_eq!(
            resolve_scroll_action(TermMode::default(), 4, 0, (0, 0), &none),
            ScrollAction::DisplayDelta(4)
        );
    }

    #[test]
    fn parsed_tui_escape_sequences_switch_scroll_behavior_end_to_end() {
        let size = TermSize { columns: 80, lines: 24, cell_width: px(8.), cell_height: px(16.) };
        let mut term = Term::new(term::Config::default(), &size, VoidListener);
        let mut parser: Processor = Processor::new();
        let none = Modifiers::default();

        // Enter fullscreen TUI agent mode (alt screen + SGR mouse capture).
        parser.advance(&mut term, b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1006h");
        assert_eq!(
            resolve_scroll_action(*term.mode(), 1, 0, (4, 8), &none),
            ScrollAction::Write(b"\x1b[<64;5;9M".to_vec())
        );

        // Exit TUI agent back to shell prompt.
        parser.advance(&mut term, b"\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?1049l");
        assert_eq!(
            resolve_scroll_action(*term.mode(), 3, 0, (4, 8), &none),
            ScrollAction::DisplayDelta(3)
        );
    }

    #[test]
    fn accumulates_fractional_trackpad_scroll_and_resets_on_direction_flip() {
        let mut rem = 0.0;
        assert_eq!(accumulate_scroll_steps(&mut rem, 0.35), 0);
        assert_eq!(accumulate_scroll_steps(&mut rem, 0.35), 0);
        assert_eq!(accumulate_scroll_steps(&mut rem, 0.35), 1);
        assert!((rem - 0.05).abs() < 1e-5);

        // Flipping scroll direction clears stale opposite-sign remainder immediately.
        assert_eq!(accumulate_scroll_steps(&mut rem, -1.2), -1);
        assert!((rem + 0.2).abs() < 1e-5);
    }

    #[test]
    fn detects_plain_and_scheme_less_urls_with_clean_punctuation_trimming() {
        let line = "→ Codey dev: http://localhost:18955  (ctrl+c to stop)";
        let idx = line.find("localhost").unwrap();
        let (_, _, url) = find_url_at_byte(line, idx).unwrap();
        assert_eq!(url, "http://localhost:18955");
        assert!(find_url_at_byte(line, 0).is_none());

        let parens = "Preview at (http://127.0.0.1:5173/dashboard?tab=1).";
        let idx = parens.find("127.0.0.1").unwrap();
        let (_, _, url) = find_url_at_byte(parens, idx).unwrap();
        assert_eq!(url, "http://127.0.0.1:5173/dashboard?tab=1");

        let wiki = "See https://en.wikipedia.org/wiki/Rust_(programming_language).";
        let idx = wiki.find("Rust_").unwrap();
        let (_, _, url) = find_url_at_byte(wiki, idx).unwrap();
        assert_eq!(url, "https://en.wikipedia.org/wiki/Rust_(programming_language)");

        let ipv6 = "Listening on http://[::1]:3000/api";
        let idx = ipv6.find("::1").unwrap();
        let (_, _, url) = find_url_at_byte(ipv6, idx).unwrap();
        assert_eq!(url, "http://[::1]:3000/api");

        let bare = "Server listening on localhost:18955/app, ready!";
        let idx = bare.find("18955").unwrap();
        let (_, _, url) = find_url_at_byte(bare, idx).unwrap();
        assert_eq!(url, "http://localhost:18955/app");

        let bare_zero = "Bind 0.0.0.0:8000";
        let idx = bare_zero.find("8000").unwrap();
        let (_, _, url) = find_url_at_byte(bare_zero, idx).unwrap();
        assert_eq!(url, "http://0.0.0.0:8000");

        let not_url = "user@localhost:3000 or /tmp/localhost:3000";
        assert!(find_url_at_byte(not_url, not_url.find("3000").unwrap()).is_none());
        assert!(find_url_at_byte(not_url, not_url.rfind("3000").unwrap()).is_none());
    }

    #[test]
    fn detects_wrapped_urls_and_osc8_hyperlinks_in_terminal_grid() {
        let size = TermSize { columns: 30, lines: 10, cell_width: px(8.), cell_height: px(16.) };
        let mut term = Term::new(term::Config::default(), &size, VoidListener);
        let mut parser: Processor = Processor::new();

        // Line wraps inside the URL across row 0 and row 1.
        parser.advance(&mut term, b"dev: http://localhost:18955/very/long/path/page\r\n");
        let m0 = detect_link_in_term(&term, size, GridPoint::new(Line(0), Column(10))).unwrap();
        assert_eq!(m0.url, "http://localhost:18955/very/long/path/page");
        assert_eq!(m0.spans, vec![(0, 5, 30), (1, 0, 17)]);

        let m1 = detect_link_in_term(&term, size, GridPoint::new(Line(1), Column(5))).unwrap();
        assert_eq!(m1, m0);

        // OSC 8 explicit hyperlink on row 2.
        parser.advance(&mut term, b"\x1b]8;;http://localhost:18955\x1b\\Open Codey\x1b]8;;\x1b\\\r\n");
        let m2 = detect_link_in_term(&term, size, GridPoint::new(Line(2), Column(3))).unwrap();
        assert_eq!(m2.url, "http://localhost:18955");
        assert_eq!(m2.spans, vec![(2, 0, 10)]);
    }
}
