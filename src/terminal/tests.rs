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
        let listener = Listener(tx);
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
            size,
            term.clone(),
            listener,
            from_view,
        ));

        to_remote.send(RemoteMsg::Resize { cols: 100, rows: 30 }).unwrap();
        to_remote.send(RemoteMsg::Input(b"pwd; echo remote-$((40+2))\r".to_vec())).unwrap();
        let drawn = async {
            while !screen(&term).contains("remote-42") {
                events.next().await.expect("the shell is still there");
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
        let listener = Listener(tx);
        let term = Arc::new(FairMutex::new(Term::new(term::Config::default(), &size, listener.clone())));
        let (_to_remote, from_view) = tokio::sync::mpsc::unbounded_channel();
        let connect = async { Err(anyhow::anyhow!("unknown service 'codeany.pty'")) };
        run_remote(
            connect,
            "mini".into(),
            std::future::ready(Ok(None)),
            None,
            size,
            term.clone(),
            listener,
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
}

#[cfg(test)]
mod shell_command_tests {
    use std::path::PathBuf;

    use alacritty_terminal::term::TermMode;
    use gpui_kit::{Keystroke, Modifiers};

    use super::super::input::{
        format_pasted_paths, keystroke_to_bytes, utf16_to_utf8_offset, utf8_to_utf16_offset,
    };
    use super::super::shell_command;

    #[cfg(not(windows))]
    #[test]
    fn quotes_the_program_and_sets_env() {
        let env = vec![("API_KEY".to_string(), "it's".to_string())];
        assert_eq!(shell_command("/opt/my agent/codex", &["login"], &env), r"API_KEY='it'\''s' '/opt/my agent/codex' login");
        assert_eq!(shell_command("/usr/bin/agy", &[], &[]), "'/usr/bin/agy'");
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
}
