//! Remote PTY transport, persistent mux attachment, SSH fallback, and reconnect loops.

use super::*;

/// Carry a shell on the device `connect` reaches to `term`: its output in,
/// keys and sizes out, until either side ends.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_remote(
    connect: impl Future<Output = anyhow::Result<crate::remote::Ws>>,
    device: String,
    resolve_cwd: impl Future<Output = anyhow::Result<Option<PathBuf>>>,
    bot: Option<String>,
    size: TermSize,
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    mut from_view: tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
) {
    use crate::i18n::{t, tf};
    use serde_json::{Value, json};

    let mut parser: Processor = Processor::new();
    let mut print = |term: &FairMutex<Term<Listener>>, bytes: &[u8]| {
        // A program that never ends a synchronized update still gets drawn.
        if parser.sync_timeout().sync_timeout().is_some_and(|at| at <= std::time::Instant::now()) {
            parser.stop_sync(&mut *term.lock());
        }
        parser.advance(&mut *term.lock(), bytes);
        listener.send_event(TermEvent::Wakeup);
    };
    let refused = |err: String| {
        let mut text = tf("Could not open a terminal on {device}: {err}", &[("device", device.clone()), ("err", err.clone())]);
        // An older Codey there has no terminal to offer.
        if err.contains("unknown service") {
            text.push_str("\r\n");
            text.push_str(t("Update Codey on that device to use its terminal here."));
        }
        text.replace('\n', "\r\n").replace("\r\r\n", "\r\n")
    };

    let opened = async {
        let cwd = resolve_cwd.await?;
        let ws = connect.await?;
        let (mut sink, mut stream) = ws.split();
        let open = json!({ "open": { "cwd": cwd, "bot": bot, "cols": size.columns, "rows": size.lines } });
        sink.send(Message::Text(open.to_string().into())).await?;
        anyhow::Ok((sink, stream.next().await, stream))
    };
    let (mut sink, mut stream) = match tokio::time::timeout(std::time::Duration::from_secs(20), opened).await {
        Ok(Ok((sink, Some(Ok(Message::Text(reply))), stream))) => {
            let reply: Value = serde_json::from_str(&reply).unwrap_or_default();
            if let Some(err) = reply["error"].as_str() {
                print(&term, refused(err.to_string()).as_bytes());
                listener.send_event(TermEvent::Exit);
                return;
            }
            (sink, stream)
        }
        other => {
            let err = match other {
                Ok(Err(err)) => format!("{err:#}"),
                Err(_) => t("that device did not answer").to_string(),
                Ok(Ok(_)) => t("the connection closed").to_string(),
            };
            print(&term, refused(err).as_bytes());
            listener.send_event(TermEvent::Exit);
            return;
        }
    };

    loop {
        tokio::select! {
            message = stream.next() => match message {
                Some(Ok(Message::Binary(bytes))) => print(&term, &bytes),
                // `{"exit":true}`: the shell ended.
                Some(Ok(Message::Text(_))) | Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            message = from_view.recv() => {
                let message = match message {
                    Some(RemoteMsg::Input(bytes)) => Message::Binary(bytes.into()),
                    Some(RemoteMsg::Resize { cols, rows }) => {
                        Message::Text(json!({ "resize": { "cols": cols, "rows": rows } }).to_string().into())
                    }
                    // The view closed: so does the shell.
                    None => {
                        let _ = sink.close().await;
                        return;
                    }
                };
                if sink.send(message).await.is_err() {
                    break;
                }
            }
        }
    }
    listener.send_event(TermEvent::Exit);
}

/// Attach to a persistent multiplexer session on `codeany.pty`, replaying its
/// buffered scrollback, streaming live output + structured metadata, and
/// automatically reconnecting across network switches or sleep/wake cycles.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_mux(
    machine: Option<String>,
    device: String,
    session_id: String,
    cwd: Option<PathBuf>,
    mut restart: bool,
    size: TermSize,
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    meta_tx: mpsc::UnboundedSender<crate::pty_host::MuxMeta>,
    mut from_view: tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
) {
    use crate::i18n::{t, tf};
    use serde_json::{Value, json};
    use std::time::Duration;

    let mut parser: Processor = Processor::new();
    let mut print = |term: &FairMutex<Term<Listener>>, bytes: &[u8]| {
        if parser.sync_timeout().sync_timeout().is_some_and(|at| at <= std::time::Instant::now()) {
            parser.stop_sync(&mut *term.lock());
        }
        parser.advance(&mut *term.lock(), bytes);
        listener.send_event(TermEvent::Wakeup);
    };
    let refused = |err: String| {
        let mut text = tf(
            "Could not open a terminal on {device}: {err}",
            &[("device", device.clone()), ("err", err.clone())],
        );
        if err.contains("unknown service") {
            text.push_str("\r\n");
            text.push_str(t("Update Codey on that device to use its terminal here."));
        }
        text.replace('\n', "\r\n").replace("\r\r\n", "\r\n")
    };

    let mut cols = size.columns as u16;
    let mut rows = size.lines as u16;
    let mut attached_once = false;
    let mut legacy_open = false;
    let mut backoff_ms: u64 = 400;

    loop {
        let opened = async {
            let ws = crate::agl_bridge::open(machine.as_deref(), crate::pty_host::SERVICE).await?;
            let (mut sink, mut stream) = ws.split();
            let req = if legacy_open {
                json!({ "open": { "cwd": cwd, "cols": cols, "rows": rows } })
            } else {
                json!({
                    "attach": {
                        "id": session_id,
                        "cwd": cwd,
                        "cols": cols,
                        "rows": rows,
                        "restart": restart,
                    }
                })
            };
            sink.send(Message::Text(req.to_string().into())).await?;
            anyhow::Ok((sink, stream.next().await, stream))
        };

        let (mut sink, mut stream) = match tokio::time::timeout(Duration::from_secs(20), opened).await {
            Ok(Ok((sink, Some(Ok(Message::Text(reply))), stream))) => {
                let reply: Value = serde_json::from_str(&reply).unwrap_or_default();
                if let Some(err) = reply["error"].as_str() {
                    // Older remote `codey serve` only knows `open`, not `attach`:
                    // fall back transparently once.
                    if !legacy_open && err.contains("unknown request") {
                        legacy_open = true;
                        continue;
                    }
                    if !attached_once {
                        print(&term, refused(err.to_string()).as_bytes());
                        listener.send_event(TermEvent::Exit);
                        return;
                    }
                    // Transient error during reconnect: retry with backoff.
                    if !wait_for_reconnect(&mut from_view, &mut cols, &mut rows, backoff_ms).await {
                        return;
                    }
                    backoff_ms = (backoff_ms * 2).min(5_000);
                    continue;
                }
                if attached_once && !legacy_open {
                    // Clear the screen cleanly before the daemon replays its scrollback.
                    print(&term, b"\x1bc");
                }
                if let Ok(meta) = serde_json::from_value::<crate::pty_host::MuxMeta>(reply["meta"].clone()) {
                    let _ = meta_tx.unbounded_send(meta);
                }
                attached_once = true;
                restart = false;
                backoff_ms = 400;
                (sink, stream)
            }
            other => {
                if !attached_once {
                    if let (Some(ssh_machine), Ok(Err(err))) = (machine.as_deref(), &other)
                        && crate::ssh::is_ssh(ssh_machine)
                            && crate::ssh::is_pty_unsupported(err)
                            && run_ssh_fallback(
                                ssh_machine,
                                cwd.as_deref(),
                                size,
                                cols,
                                rows,
                                term.clone(),
                                listener.clone(),
                                &mut from_view,
                            )
                            .await
                        {
                            return;
                        }
                    let err = match other {
                        Ok(Err(err)) => format!("{err:#}"),
                        Err(_) => t("that device did not answer").to_string(),
                        Ok(Ok(_)) => t("the connection closed").to_string(),
                    };
                    print(&term, refused(err).as_bytes());
                    listener.send_event(TermEvent::Exit);
                    return;
                }
                if !wait_for_reconnect(&mut from_view, &mut cols, &mut rows, backoff_ms).await {
                    return;
                }
                backoff_ms = (backoff_ms * 2).min(5_000);
                continue;
            }
        };

        let mut shell_exited = false;
        loop {
            tokio::select! {
                message = stream.next() => match message {
                    Some(Ok(Message::Binary(bytes))) => print(&term, &bytes),
                    Some(Ok(Message::Text(text))) => {
                        let msg: Value = serde_json::from_str(&text).unwrap_or_default();
                        if msg["exit"].as_bool() == Some(true) {
                            shell_exited = true;
                            break;
                        }
                        if msg["meta"].is_object()
                            && let Ok(meta) = serde_json::from_value::<crate::pty_host::MuxMeta>(msg["meta"].clone()) {
                                let _ = meta_tx.unbounded_send(meta);
                            }
                    }
                    // Transport drop: break inner loop to auto-reconnect!
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                },
                message = from_view.recv() => {
                    let message = match message {
                        Some(RemoteMsg::Input(bytes)) => Message::Binary(bytes.into()),
                        Some(RemoteMsg::Resize { cols: c, rows: r }) => {
                            cols = c;
                            rows = r;
                            Message::Text(json!({ "resize": { "cols": c, "rows": r } }).to_string().into())
                        }
                        // The view closed: detach cleanly while the daemon keeps the session alive.
                        None => {
                            let _ = sink.close().await;
                            return;
                        }
                    };
                    if sink.send(message).await.is_err() {
                        break;
                    }
                }
            }
        }

        if shell_exited || legacy_open {
            listener.send_event(TermEvent::Exit);
            return;
        }
        // Connection dropped while shell is still alive on daemon/VPS: auto-reconnect!
        if !wait_for_reconnect(&mut from_view, &mut cols, &mut rows, backoff_ms).await {
            return;
        }
        backoff_ms = (backoff_ms * 2).min(5_000);
    }
}

/// Fall back to a direct `ssh -t` shell inside a local PTY when an SSH server
/// is still running an older `codey serve` that does not yet expose `/pty`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_ssh_fallback(
    machine: &str,
    cwd: Option<&std::path::Path>,
    size: TermSize,
    mut cols: u16,
    mut rows: u16,
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    from_view: &mut tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
) -> bool {
    let Some((program, args, extra_env)) = crate::ssh::shell(machine, cwd, None, None) else {
        return false;
    };
    let mut pending_input = Vec::new();
    loop {
        match from_view.try_recv() {
            Ok(RemoteMsg::Resize { cols: c, rows: r }) => {
                cols = c;
                rows = r;
            }
            Ok(RemoteMsg::Input(bytes)) => pending_input.push(bytes),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return true,
        }
    }

    let mut env = std::collections::HashMap::new();
    env.insert("TERM".to_string(), "xterm-256color".to_string());
    env.insert("COLORTERM".to_string(), "truecolor".to_string());
    env.insert("TERM_PROGRAM".to_string(), "codey".to_string());
    env.insert("PATH".to_string(), crate::surfaces::shell_path().to_string_lossy().into_owned());
    env.extend(extra_env);

    let options = tty::Options {
        shell: Some(tty::Shell::new(program, args)),
        working_directory: None,
        drain_on_exit: true,
        env,
        #[cfg(windows)]
        escape_args: true,
    };
    let window_size = WindowSize {
        num_lines: rows,
        num_cols: cols,
        cell_width: f32::from(size.cell_width) as u16,
        cell_height: f32::from(size.cell_height) as u16,
    };
    let Ok(pty) = tty::new(&options, window_size, 0) else {
        return false;
    };
    let Ok(event_loop) = EventLoop::new(term, listener, pty, true, false) else {
        return false;
    };
    let mut notifier = Notifier(event_loop.channel());
    event_loop.spawn();

    for bytes in pending_input {
        notifier.notify(bytes);
    }
    while let Some(msg) = from_view.recv().await {
        match msg {
            RemoteMsg::Input(bytes) => notifier.notify(bytes),
            RemoteMsg::Resize { cols: c, rows: r } => {
                cols = c;
                rows = r;
                notifier.on_resize(WindowSize {
                    num_lines: rows,
                    num_cols: cols,
                    cell_width: f32::from(size.cell_width) as u16,
                    cell_height: f32::from(size.cell_height) as u16,
                });
            }
        }
    }
    let _ = notifier.0.send(Msg::Shutdown);
    true
}

/// Sleep `delay_ms` before re-attaching while still tracking resize events and
/// exiting immediately if the view is closed.
async fn wait_for_reconnect(
    from_view: &mut tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
    cols: &mut u16,
    rows: &mut u16,
    delay_ms: u64,
) -> bool {
    let sleep = tokio::time::sleep(std::time::Duration::from_millis(delay_ms));
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return true,
            msg = from_view.recv() => match msg {
                Some(RemoteMsg::Resize { cols: c, rows: r }) => {
                    *cols = c;
                    *rows = r;
                }
                Some(RemoteMsg::Input(_)) => {}
                None => return false,
            }
        }
    }
}
