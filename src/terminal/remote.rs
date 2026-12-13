//! Remote PTY transport, persistent mux attachment, SSH fallback, and reconnect loops.

use std::time::{Duration, Instant};

use futures::FutureExt as _;

use super::*;

#[derive(Clone, Copy)]
pub(super) struct RemoteKeepalive {
    /// How often to probe an idle remote PTY WebSocket with a Ping frame.
    pub(super) ping_interval: Duration,
    /// When the user types after this much silence from the server, immediately
    /// piggyback a Ping so half-open links are detected quickly instead of
    /// silently swallowing keystrokes.
    pub(super) input_probe_after: Duration,
    /// How long to wait for any frame after sending a Ping before reconnecting.
    pub(super) pong_timeout: Duration,
    /// Hard idle deadline with zero frames received from the peer.
    pub(super) idle_timeout: Duration,
    /// Max time a single `sink.send(...)` may block before declaring the link stalled.
    pub(super) write_timeout: Duration,
    /// Timeout for establishing a connection / completing the attach handshake.
    pub(super) connect_timeout: Duration,
}

impl RemoteKeepalive {
    fn tick_period(self) -> Duration {
        let half_pong = self.pong_timeout / 2;
        self.ping_interval
            .min(half_pong)
            .max(Duration::from_millis(20))
    }
}

const REMOTE_KEEPALIVE: RemoteKeepalive = RemoteKeepalive {
    ping_interval: Duration::from_secs(20),
    input_probe_after: Duration::from_secs(5),
    pong_timeout: Duration::from_secs(12),
    idle_timeout: Duration::from_secs(60),
    write_timeout: Duration::from_secs(15),
    connect_timeout: Duration::from_secs(20),
};

async fn ws_send<S>(sink: &mut S, msg: Message, timeout: Duration) -> bool
where
    S: futures::Sink<Message> + Unpin,
{
    matches!(tokio::time::timeout(timeout, sink.send(msg)).await, Ok(Ok(())))
}

async fn ws_close<S>(sink: &mut S)
where
    S: futures::Sink<Message> + Unpin,
{
    let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
}

/// Carry a shell on the device `connect` reaches to `term`: its output in,
/// keys and sizes out, until either side ends.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_remote(
    connect: impl Future<Output = anyhow::Result<crate::remote::Ws>>,
    device: String,
    resolve_cwd: impl Future<Output = anyhow::Result<Option<PathBuf>>>,
    bot: Option<String>,
    command: Option<(String, bool)>,
    size: TermSize,
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    remote_exit: Option<mpsc::UnboundedSender<Option<bool>>>,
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
    let emit_exit = |success: Option<bool>| {
        if let Some(tx) = &remote_exit {
            let _ = tx.unbounded_send(success);
        } else {
            listener.send_event(TermEvent::Exit);
        }
    };

    let one_shot_cmd = command.as_ref().filter(|(_, keep_open)| !*keep_open).map(|(c, _)| c.clone());
    let mut cols = size.columns as u16;
    let mut rows = size.lines as u16;
    let mut pending_input: Vec<Vec<u8>> = Vec::new();
    let mut measured = match wait_initial_resize(&mut from_view, &mut cols, &mut rows, &mut pending_input, 250).await {
        InitialResize::Closed => return,
        InitialResize::Ready { measured } => measured,
    };

    let (mut sink, mut stream) = match tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let cwd = resolve_cwd.await?;
        let ws = connect.await?;
        anyhow::Ok((cwd, ws))
    })
    .await
    {
        Ok(Ok((cwd, ws))) => {
            if !drain_pending_view_msgs(&mut from_view, &mut cols, &mut rows, &mut pending_input, &mut measured) {
                return;
            }
            let (mut sink, stream) = ws.split();
            let mut open_obj = json!({ "cwd": cwd, "bot": bot, "cols": cols, "rows": rows });
            if let Some(cmd) = &one_shot_cmd {
                open_obj["command"] = json!(cmd);
            }
            let open = json!({ "open": open_obj });
            if let Err(err) = sink.send(Message::Text(open.to_string().into())).await {
                print(&term, refused(format!("{err:#}")).as_bytes());
                emit_exit(Some(false));
                return;
            }
            (sink, stream)
        }
        other => {
            let err = match other {
                Ok(Err(err)) => format!("{err:#}"),
                Err(_) => t("that device did not answer").to_string(),
                Ok(Ok(_)) => unreachable!(),
            };
            print(&term, refused(err).as_bytes());
            emit_exit(Some(false));
            return;
        }
    };
    let server_ran_command = match tokio::time::timeout(std::time::Duration::from_secs(20), stream.next()).await {
        Ok(Some(Ok(Message::Text(reply)))) => {
            let reply: Value = serde_json::from_str(&reply).unwrap_or_default();
            if let Some(err) = reply["error"].as_str() {
                print(&term, refused(err.to_string()).as_bytes());
                emit_exit(Some(false));
                return;
            }
            reply["command"].as_bool().unwrap_or(false)
        }
        other => {
            let err = match other {
                Ok(Some(Err(err))) => format!("{err:#}"),
                Err(_) => t("that device did not answer").to_string(),
                _ => t("the connection closed").to_string(),
            };
            print(&term, refused(err).as_bytes());
            emit_exit(Some(false));
            return;
        }
    };

    let keepalive = REMOTE_KEEPALIVE;
    let (prev_cols, prev_rows) = (cols, rows);
    if !drain_pending_view_msgs(&mut from_view, &mut cols, &mut rows, &mut pending_input, &mut measured) {
        ws_close(&mut sink).await;
        return;
    }
    if (cols, rows) != (prev_cols, prev_rows) {
        let msg = json!({ "resize": { "cols": cols, "rows": rows } }).to_string();
        if !ws_send(&mut sink, Message::Text(msg.into()), keepalive.write_timeout).await {
            emit_exit(Some(false));
            return;
        }
    }
    if let Some((cmd, keep_open)) = command {
        if keep_open {
            let _ = ws_send(&mut sink, Message::Binary(format!("{cmd}\r").into_bytes().into()), keepalive.write_timeout).await;
        } else if !server_ran_command {
            // Older remote `pty_host` ignored `open.command` and opened a login shell:
            // run the command in that shell and exit with its status.
            let _ = ws_send(
                &mut sink,
                Message::Binary(format!("{cmd}; exit $?\r").into_bytes().into()),
                keepalive.write_timeout,
            )
            .await;
        }
    }
    for bytes in pending_input.drain(..) {
        if !ws_send(&mut sink, Message::Binary(bytes.into()), keepalive.write_timeout).await {
            emit_exit(Some(false));
            return;
        }
    }

    let tick_period = keepalive.tick_period();
    let mut keepalive_tick = tokio::time::interval(tick_period);
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    keepalive_tick.tick().await;
    let mut last_seen = Instant::now();
    let mut last_seen_wall = std::time::SystemTime::now();
    let mut pending_probe_since: Option<Instant> = None;

    let mut exit_success: Option<bool> = None;
    loop {
        tokio::select! {
            message = stream.next() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    last_seen = Instant::now();
                    last_seen_wall = std::time::SystemTime::now();
                    pending_probe_since = None;
                    print(&term, &bytes);
                }
                // `{"exit":true,"success":...}`: the shell or command ended.
                Some(Ok(Message::Text(text))) => {
                    let msg: Value = serde_json::from_str(&text).unwrap_or_default();
                    exit_success = msg["success"].as_bool();
                    break;
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(Message::Ping(data))) => {
                    last_seen = Instant::now();
                    last_seen_wall = std::time::SystemTime::now();
                    pending_probe_since = None;
                    if !ws_send(&mut sink, Message::Pong(data), keepalive.write_timeout).await {
                        break;
                    }
                }
                Some(Ok(Message::Pong(_))) => {
                    last_seen = Instant::now();
                    last_seen_wall = std::time::SystemTime::now();
                    pending_probe_since = None;
                }
                Some(Ok(_)) => {
                    last_seen = Instant::now();
                    last_seen_wall = std::time::SystemTime::now();
                    pending_probe_since = None;
                }
            },
            _ = keepalive_tick.tick() => {
                if last_seen.elapsed() >= keepalive.idle_timeout
                    || pending_probe_since.is_some_and(|at| at.elapsed() >= keepalive.pong_timeout)
                {
                    break;
                }
                let wall_stale = last_seen_wall
                    .elapsed()
                    .is_ok_and(|d| d >= keepalive.ping_interval);
                if pending_probe_since.is_none()
                    && (last_seen.elapsed() >= keepalive.ping_interval || wall_stale)
                {
                    if !ws_send(&mut sink, Message::Ping(Vec::new().into()), keepalive.write_timeout).await {
                        break;
                    }
                    pending_probe_since = Some(Instant::now());
                }
            }
            message = from_view.recv() => {
                let (is_input, message) = match message {
                    Some(RemoteMsg::Input(bytes)) => (true, Message::Binary(bytes.into())),
                    Some(RemoteMsg::Resize { cols, rows }) => (
                        false,
                        Message::Text(json!({ "resize": { "cols": cols, "rows": rows } }).to_string().into()),
                    ),
                    // The view closed: so does the shell.
                    None => {
                        ws_close(&mut sink).await;
                        return;
                    }
                };
                if !ws_send(&mut sink, message, keepalive.write_timeout).await {
                    break;
                }
                if is_input && pending_probe_since.is_none() {
                    let silent = last_seen.elapsed() >= keepalive.input_probe_after
                        || last_seen_wall
                            .elapsed()
                            .is_ok_and(|d| d >= keepalive.input_probe_after);
                    if silent {
                        if !ws_send(&mut sink, Message::Ping(Vec::new().into()), keepalive.write_timeout).await {
                            break;
                        }
                        pending_probe_since = Some(Instant::now());
                    }
                }
            }
        }
    }
    emit_exit(exit_success);
}

/// Attach to a persistent multiplexer session on `codey.pty`, replaying its
/// buffered scrollback, streaming live output + structured metadata, and
/// automatically reconnecting across network switches or sleep/wake cycles.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_mux(
    machine: Option<String>,
    device: String,
    session_id: String,
    cwd: Option<PathBuf>,
    restart: bool,
    size: TermSize,
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    meta_tx: mpsc::UnboundedSender<crate::pty_host::MuxMeta>,
    reconnecting_tx: mpsc::UnboundedSender<bool>,
    from_view: tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
) {
    let connect_machine = machine.clone();
    run_mux_with_connector(
        machine,
        device,
        session_id,
        cwd,
        restart,
        size,
        term,
        listener,
        meta_tx,
        reconnecting_tx,
        from_view,
        REMOTE_KEEPALIVE,
        move || {
            let m = connect_machine.clone();
            async move { crate::agl_bridge::open(m.as_deref(), crate::pty_host::SERVICE).await }
        },
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_mux_with_connector<F, Fut>(
    machine: Option<String>,
    device: String,
    session_id: String,
    cwd: Option<PathBuf>,
    mut restart: bool,
    size: TermSize,
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    meta_tx: mpsc::UnboundedSender<crate::pty_host::MuxMeta>,
    reconnecting_tx: mpsc::UnboundedSender<bool>,
    mut from_view: tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
    keepalive: RemoteKeepalive,
    mut connect_ws: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<crate::remote::Ws>>,
{
    use crate::i18n::{t, tf};
    use serde_json::{Value, json};

    let mut parser: Processor = Processor::new();
    let print = |parser: &mut Processor, term: &FairMutex<Term<Listener>>, bytes: &[u8]| {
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

    let is_remote = machine.is_some();
    let mut reconnecting_state = false;
    let mut set_reconnecting = |next: bool| {
        if reconnecting_state != next {
            reconnecting_state = next;
            let _ = reconnecting_tx.unbounded_send(next);
        }
    };

    let mut cols = size.columns as u16;
    let mut rows = size.lines as u16;
    let mut pending_input: Vec<Vec<u8>> = Vec::new();
    let mut attached_once = false;
    let mut legacy_open = false;
    let mut backoff_ms: u64 = 400;

    // Wait for the view's first settled layout bounds so the PTY starts
    // (or reattaches) at the real pane width instead of hardcoded 80x24.
    let mut measured = match wait_initial_resize(&mut from_view, &mut cols, &mut rows, &mut pending_input, 500).await {
        InitialResize::Closed => return,
        InitialResize::Ready { measured } => measured,
    };

    loop {
        if !drain_pending_view_msgs(&mut from_view, &mut cols, &mut rows, &mut pending_input, &mut measured) {
            return;
        }

        // Connect first and drain any layout resizes that arrived while connecting
        // before sending `attach` with the freshest dimensions.
        let ws = match tokio::time::timeout(keepalive.connect_timeout, connect_ws()).await {
            Ok(Ok(ws)) => ws,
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
                        Ok(Ok(_)) => unreachable!(),
                    };
                    print(&mut parser, &term, refused(err).as_bytes());
                    listener.send_event(TermEvent::Exit);
                    return;
                }
                set_reconnecting(true);
                let Some(woke_on_input) =
                    wait_for_reconnect(&mut from_view, &mut cols, &mut rows, &mut measured, backoff_ms).await
                else {
                    return;
                };
                backoff_ms = if woke_on_input { 400 } else { (backoff_ms * 2).min(5_000) };
                continue;
            }
        };

        if !drain_pending_view_msgs(&mut from_view, &mut cols, &mut rows, &mut pending_input, &mut measured) {
            let (mut sink, _) = ws.split();
            ws_close(&mut sink).await;
            return;
        }
        let attach_cols = cols;
        let attach_rows = rows;
        let sent_attach_size = measured;

        let (mut sink, mut stream) = ws.split();
        let req = if legacy_open {
            json!({ "open": { "cwd": cwd, "cols": attach_cols, "rows": attach_rows } })
        } else {
            let mut attach = json!({
                "id": session_id,
                "cwd": cwd,
                "restart": restart,
            });
            if sent_attach_size {
                attach["cols"] = json!(attach_cols);
                attach["rows"] = json!(attach_rows);
            }
            json!({ "attach": attach })
        };

        let handshake = async {
            sink.send(Message::Text(req.to_string().into())).await?;
            anyhow::Ok(stream.next().await)
        };
        let replay_plan = match tokio::time::timeout(keepalive.connect_timeout, handshake).await {
            Ok(Ok(Some(Ok(Message::Text(reply))))) => {
                let reply: Value = serde_json::from_str(&reply).unwrap_or_default();
                if let Some(err) = reply["error"].as_str() {
                    // Older remote `codey serve` only knows `open`, not `attach`:
                    // fall back transparently once.
                    if !legacy_open && err.contains("unknown request") {
                        legacy_open = true;
                        continue;
                    }
                    if !attached_once {
                        print(&mut parser, &term, refused(err.to_string()).as_bytes());
                        listener.send_event(TermEvent::Exit);
                        return;
                    }
                    // Transient error during reconnect: retry with backoff.
                    set_reconnecting(true);
                    let Some(woke_on_input) =
                        wait_for_reconnect(&mut from_view, &mut cols, &mut rows, &mut measured, backoff_ms).await
                    else {
                        return;
                    };
                    backoff_ms = if woke_on_input { 400 } else { (backoff_ms * 2).min(5_000) };
                    continue;
                }
                if attached_once && !legacy_open {
                    // Reset parser and screen cleanly before the daemon replays its scrollback.
                    parser = Processor::new();
                    print(&mut parser, &term, b"\x1bc");
                }
                if let Ok(meta) = serde_json::from_value::<crate::pty_host::MuxMeta>(reply["meta"].clone()) {
                    let _ = meta_tx.unbounded_send(meta);
                }
                attached_once = true;
                restart = false;
                backoff_ms = 400;
                set_reconnecting(false);
                parse_replay_plan(&reply)
            }
            other => {
                if !attached_once {
                    let err = match other {
                        Ok(Err(err)) => format!("{err:#}"),
                        Ok(Ok(Some(Err(err)))) => format!("{err:#}"),
                        Err(_) => t("that device did not answer").to_string(),
                        _ => t("the connection closed").to_string(),
                    };
                    print(&mut parser, &term, refused(err).as_bytes());
                    listener.send_event(TermEvent::Exit);
                    return;
                }
                set_reconnecting(true);
                let Some(woke_on_input) =
                    wait_for_reconnect(&mut from_view, &mut cols, &mut rows, &mut measured, backoff_ms).await
                else {
                    return;
                };
                backoff_ms = if woke_on_input { 400 } else { (backoff_ms * 2).min(5_000) };
                continue;
            }
        };

        let mut shell_exited = false;
        let mut replay_disconnected = false;
        if let Some(plan) = replay_plan {
            let mut replay_buf: Vec<u8> = Vec::with_capacity(plan.total_bytes);
            let read_replay = tokio::time::timeout(Duration::from_secs(10), async {
                while replay_buf.len() < plan.total_bytes {
                    match stream.next().await {
                        Some(Ok(Message::Binary(bytes))) => {
                            replay_buf.extend_from_slice(&bytes);
                        }
                        Some(Ok(Message::Text(text))) => {
                            let msg: Value = serde_json::from_str(&text).unwrap_or_default();
                            if msg["exit"].as_bool() == Some(true) {
                                shell_exited = true;
                                break;
                            }
                            if msg["meta"].is_object()
                                && let Ok(meta) = serde_json::from_value::<crate::pty_host::MuxMeta>(msg["meta"].clone())
                            {
                                let _ = meta_tx.unbounded_send(meta);
                            }
                        }
                        Some(Ok(Message::Ping(data))) => {
                            if !ws_send(&mut sink, Message::Pong(data), keepalive.write_timeout).await {
                                replay_disconnected = true;
                                break;
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                            replay_disconnected = true;
                            break;
                        }
                        Some(Ok(_)) => {}
                    }
                }
            })
            .await;

            if read_replay.is_err() {
                replay_disconnected = true;
            }
            if !replay_buf.is_empty() {
                let split = plan.total_bytes.min(replay_buf.len());
                apply_replay(
                    &mut parser,
                    &term,
                    &replay_buf[..split],
                    plan.initial_size,
                    &plan.resizes,
                    size.cell_width,
                    size.cell_height,
                );
                listener.send_event(TermEvent::Wakeup);
                if split < replay_buf.len() {
                    print(&mut parser, &term, &replay_buf[split..]);
                }
            }
            if shell_exited {
                set_reconnecting(false);
                listener.send_event(TermEvent::Exit);
                return;
            }
            if replay_disconnected {
                set_reconnecting(true);
                let Some(woke_on_input) =
                    wait_for_reconnect(&mut from_view, &mut cols, &mut rows, &mut measured, backoff_ms).await
                else {
                    return;
                };
                backoff_ms = if woke_on_input { 400 } else { (backoff_ms * 2).min(5_000) };
                continue;
            }
        }

        if !drain_pending_view_msgs(&mut from_view, &mut cols, &mut rows, &mut pending_input, &mut measured) {
            ws_close(&mut sink).await;
            return;
        }
        if measured && (!sent_attach_size || (cols, rows) != (attach_cols, attach_rows)) {
            let msg = json!({ "resize": { "cols": cols, "rows": rows } }).to_string();
            if !ws_send(&mut sink, Message::Text(msg.into()), keepalive.write_timeout).await {
                set_reconnecting(true);
                let Some(woke_on_input) =
                    wait_for_reconnect(&mut from_view, &mut cols, &mut rows, &mut measured, backoff_ms).await
                else {
                    return;
                };
                backoff_ms = if woke_on_input { 400 } else { (backoff_ms * 2).min(5_000) };
                continue;
            }
        }
        let mut send_failed = false;
        for bytes in pending_input.drain(..) {
            if !ws_send(&mut sink, Message::Binary(bytes.into()), keepalive.write_timeout).await {
                send_failed = true;
                break;
            }
        }
        if send_failed {
            set_reconnecting(true);
            let Some(woke_on_input) =
                wait_for_reconnect(&mut from_view, &mut cols, &mut rows, &mut measured, backoff_ms).await
            else {
                return;
            };
            backoff_ms = if woke_on_input { 400 } else { (backoff_ms * 2).min(5_000) };
            continue;
        }

        let mut keepalive_tick = tokio::time::interval(keepalive.tick_period());
        keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        keepalive_tick.tick().await;
        let mut last_seen = Instant::now();
        let mut last_seen_wall = std::time::SystemTime::now();
        let mut pending_probe_since: Option<Instant> = None;

        let mut batch_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        loop {
            tokio::select! {
                message = stream.next() => match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        last_seen = Instant::now();
                        last_seen_wall = std::time::SystemTime::now();
                        pending_probe_since = None;
                        batch_buf.clear();
                        batch_buf.extend_from_slice(&bytes);
                        let mut disconnected = false;
                        let mut pending_pong = None;
                        // Drain immediately-ready frames before locking `term` so heavy
                        // agent streaming / build output parses in one batched lock.
                        while batch_buf.len() < 64 * 1024 {
                            match stream.next().now_or_never() {
                                Some(Some(Ok(Message::Binary(more)))) => {
                                    batch_buf.extend_from_slice(&more);
                                }
                                Some(Some(Ok(Message::Text(text)))) => {
                                    let msg: Value = serde_json::from_str(&text).unwrap_or_default();
                                    if msg["exit"].as_bool() == Some(true) {
                                        shell_exited = true;
                                        disconnected = true;
                                        break;
                                    }
                                    if msg["meta"].is_object()
                                        && let Ok(meta) = serde_json::from_value::<crate::pty_host::MuxMeta>(msg["meta"].clone())
                                    {
                                        let _ = meta_tx.unbounded_send(meta);
                                    }
                                }
                                Some(Some(Ok(Message::Ping(data)))) => {
                                    pending_pong = Some(data);
                                }
                                Some(Some(Ok(Message::Close(_)))) | Some(Some(Err(_))) | Some(None) => {
                                    disconnected = true;
                                    break;
                                }
                                Some(Some(Ok(_))) => {}
                                None => break,
                            }
                        }
                        print(&mut parser, &term, &batch_buf);
                        if disconnected {
                            break;
                        }
                        if let Some(data) = pending_pong
                            && !ws_send(&mut sink, Message::Pong(data), keepalive.write_timeout).await
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        last_seen = Instant::now();
                        last_seen_wall = std::time::SystemTime::now();
                        pending_probe_since = None;
                        let msg: Value = serde_json::from_str(&text).unwrap_or_default();
                        if msg["exit"].as_bool() == Some(true) {
                            shell_exited = true;
                            break;
                        }
                        if msg["meta"].is_object()
                            && let Ok(meta) = serde_json::from_value::<crate::pty_host::MuxMeta>(msg["meta"].clone())
                        {
                            let _ = meta_tx.unbounded_send(meta);
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        last_seen = Instant::now();
                        last_seen_wall = std::time::SystemTime::now();
                        pending_probe_since = None;
                        if !ws_send(&mut sink, Message::Pong(data), keepalive.write_timeout).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_seen = Instant::now();
                        last_seen_wall = std::time::SystemTime::now();
                        pending_probe_since = None;
                    }
                    // Transport drop: break inner loop to auto-reconnect!
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {
                        last_seen = Instant::now();
                        last_seen_wall = std::time::SystemTime::now();
                        pending_probe_since = None;
                    }
                },
                _ = keepalive_tick.tick(), if is_remote => {
                    if last_seen.elapsed() >= keepalive.idle_timeout
                        || pending_probe_since.is_some_and(|at| at.elapsed() >= keepalive.pong_timeout)
                    {
                        break;
                    }
                    // Also check wall-clock elapsed so waking from macOS sleep
                    // (where monotonic `Instant` pauses) triggers an immediate probe.
                    let wall_stale = last_seen_wall
                        .elapsed()
                        .is_ok_and(|d| d >= keepalive.ping_interval);
                    if pending_probe_since.is_none()
                        && (last_seen.elapsed() >= keepalive.ping_interval || wall_stale)
                    {
                        if !ws_send(&mut sink, Message::Ping(Vec::new().into()), keepalive.write_timeout).await {
                            break;
                        }
                        pending_probe_since = Some(Instant::now());
                    }
                }
                message = from_view.recv() => {
                    let mut sent_input = false;
                    match message {
                        Some(RemoteMsg::Input(bytes)) => {
                            if !ws_send(&mut sink, Message::Binary(bytes.into()), keepalive.write_timeout).await {
                                break;
                            }
                            sent_input = true;
                        }
                        Some(RemoteMsg::Resize { cols: mut c, rows: mut r }) => {
                            // Coalesce queued divider-drag resizes so we don't flood
                            // running TUI agents with redundant SIGWINCH storms.
                            let mut queued_inputs = Vec::new();
                            let mut closed = false;
                            loop {
                                match from_view.try_recv() {
                                    Ok(RemoteMsg::Resize { cols: nc, rows: nr }) => {
                                        c = nc;
                                        r = nr;
                                    }
                                    Ok(RemoteMsg::Input(bytes)) => queued_inputs.push(bytes),
                                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                                        closed = true;
                                        break;
                                    }
                                }
                            }
                            if closed {
                                ws_close(&mut sink).await;
                                return;
                            }
                            cols = c;
                            rows = r;
                            measured = true;
                            if !ws_send(
                                &mut sink,
                                Message::Text(json!({ "resize": { "cols": c, "rows": r } }).to_string().into()),
                                keepalive.write_timeout,
                            )
                            .await
                            {
                                break;
                            }
                            let mut failed = false;
                            for input in queued_inputs {
                                if !ws_send(&mut sink, Message::Binary(input.into()), keepalive.write_timeout).await {
                                    failed = true;
                                    break;
                                }
                                sent_input = true;
                            }
                            if failed {
                                break;
                            }
                        }
                        // The view closed: detach cleanly while the daemon keeps the session alive.
                        None => {
                            ws_close(&mut sink).await;
                            return;
                        }
                    }
                    if is_remote && sent_input && pending_probe_since.is_none() {
                        let silent = last_seen.elapsed() >= keepalive.input_probe_after
                            || last_seen_wall
                                .elapsed()
                                .is_ok_and(|d| d >= keepalive.input_probe_after);
                        if silent {
                            if !ws_send(&mut sink, Message::Ping(Vec::new().into()), keepalive.write_timeout).await {
                                break;
                            }
                            pending_probe_since = Some(Instant::now());
                        }
                    }
                }
            }
        }

        if shell_exited || legacy_open {
            set_reconnecting(false);
            listener.send_event(TermEvent::Exit);
            return;
        }
        // Connection dropped (or went half-open) while shell is still alive on daemon/VPS: auto-reconnect!
        ws_close(&mut sink).await;
        set_reconnecting(true);
        let Some(woke_on_input) =
            wait_for_reconnect(&mut from_view, &mut cols, &mut rows, &mut measured, backoff_ms).await
        else {
            return;
        };
        backoff_ms = if woke_on_input { 400 } else { (backoff_ms * 2).min(5_000) };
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReplayPlan {
    pub(super) total_bytes: usize,
    pub(super) initial_size: (u16, u16),
    pub(super) resizes: Vec<(usize, u16, u16)>,
}

pub(super) fn parse_replay_plan(reply: &serde_json::Value) -> Option<ReplayPlan> {
    let total_bytes = reply.get("replay_bytes")?.as_u64()? as usize;
    if total_bytes == 0 {
        return None;
    }
    let replay_cols = reply.get("replay_cols")?.as_u64()?.clamp(2, 1000) as u16;
    let replay_rows = reply.get("replay_rows")?.as_u64()?.clamp(1, 1000) as u16;
    let mut resizes: Vec<(usize, u16, u16)> = reply
        .get("replay_resizes")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| {
                    let tuple = entry.as_array()?;
                    if tuple.len() < 3 {
                        return None;
                    }
                    let offset = tuple[0].as_u64()? as usize;
                    let cols = tuple[1].as_u64()?.clamp(2, 1000) as u16;
                    let rows = tuple[2].as_u64()?.clamp(1, 1000) as u16;
                    Some((offset.min(total_bytes), cols, rows))
                })
                .collect()
        })
        .unwrap_or_default();
    resizes.sort_by_key(|&(offset, _, _)| offset);
    Some(ReplayPlan {
        total_bytes,
        initial_size: (replay_cols, replay_rows),
        resizes,
    })
}

/// Replay a historical PTY scrollback snapshot at the exact `(cols, rows)`
/// dimensions that were active when each segment was emitted, then restore the
/// terminal grid to the view's live dimensions — all under a single `term` lock
/// so `render` never sees an intermediate size and zsh `PROMPT_SP` / Ink inline
/// TUIs never corrupt or leave ghost lines across width changes.
pub(super) fn apply_replay<T: EventListener>(
    parser: &mut Processor,
    term: &FairMutex<Term<T>>,
    replay_bytes: &[u8],
    initial_size: (u16, u16),
    resizes: &[(usize, u16, u16)],
    cell_width: Pixels,
    cell_height: Pixels,
) {
    let mut t = term.lock();
    let live_cols = (t.columns() as u16).max(2);
    let live_rows = (t.screen_lines() as u16).max(1);
    let mut cur = (live_cols, live_rows);

    let resize_to = |t: &mut Term<T>, cur: &mut (u16, u16), target: (u16, u16)| {
        let target = (target.0.max(2), target.1.max(1));
        if *cur != target {
            t.resize(TermSize {
                columns: target.0 as usize,
                lines: target.1 as usize,
                cell_width,
                cell_height,
            });
            *cur = target;
        }
    };

    resize_to(&mut t, &mut cur, initial_size);
    let mut pos = 0usize;
    for &(offset, cols, rows) in resizes {
        let end = offset.min(replay_bytes.len());
        if end > pos {
            parser.advance(&mut *t, &replay_bytes[pos..end]);
            pos = end;
        }
        resize_to(&mut t, &mut cur, (cols, rows));
    }
    if pos < replay_bytes.len() {
        parser.advance(&mut *t, &replay_bytes[pos..]);
    }
    resize_to(&mut t, &mut cur, (live_cols, live_rows));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InitialResize {
    Closed,
    Ready { measured: bool },
}

/// Drain any already-queued view messages, keeping the latest resize dimensions
/// and buffering any early user input. Returns `false` if the view closed.
fn drain_pending_view_msgs(
    from_view: &mut tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
    cols: &mut u16,
    rows: &mut u16,
    pending_input: &mut Vec<Vec<u8>>,
    measured: &mut bool,
) -> bool {
    loop {
        match from_view.try_recv() {
            Ok(RemoteMsg::Resize { cols: c, rows: r }) => {
                *cols = c;
                *rows = r;
                *measured = true;
            }
            Ok(RemoteMsg::Input(bytes)) => pending_input.push(bytes),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => return true,
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return false,
        }
    }
}

/// Wait briefly (up to `max_wait_ms`) for the first layout-measured resize from
/// `TerminalView::set_bounds`, then allow a short settle window (25ms) so
/// multi-frame layout shifts coalesce before the initial PTY open/attach.
pub(super) async fn wait_initial_resize(
    from_view: &mut tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
    cols: &mut u16,
    rows: &mut u16,
    pending_input: &mut Vec<Vec<u8>>,
    max_wait_ms: u64,
) -> InitialResize {
    const SETTLE_MS: u64 = 25;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(max_wait_ms);
    let max_sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(max_sleep);

    let mut measured = false;
    let settle = tokio::time::sleep(std::time::Duration::from_secs(3600));
    tokio::pin!(settle);

    loop {
        tokio::select! {
            _ = &mut max_sleep => {
                if !drain_pending_view_msgs(from_view, cols, rows, pending_input, &mut measured) {
                    return InitialResize::Closed;
                }
                return InitialResize::Ready { measured };
            }
            _ = &mut settle, if measured => {
                if !drain_pending_view_msgs(from_view, cols, rows, pending_input, &mut measured) {
                    return InitialResize::Closed;
                }
                return InitialResize::Ready { measured };
            }
            msg = from_view.recv() => match msg {
                Some(RemoteMsg::Resize { cols: c, rows: r }) => {
                    *cols = c;
                    *rows = r;
                    measured = true;
                    let next = (tokio::time::Instant::now() + std::time::Duration::from_millis(SETTLE_MS))
                        .min(deadline);
                    settle.as_mut().reset(next);
                }
                Some(RemoteMsg::Input(bytes)) => pending_input.push(bytes),
                None => return InitialResize::Closed,
            }
        }
    }
}

/// Sleep up to `delay_ms` before re-attaching while still tracking resize events
/// and exiting immediately if the view is closed. If the user types while waiting
/// on a backoff timer, wake up early (after a small floor) so reconnect retries
/// promptly. Returns `None` if the view closed, or `Some(woke_on_input)`.
pub(super) async fn wait_for_reconnect(
    from_view: &mut tokio::sync::mpsc::UnboundedReceiver<RemoteMsg>,
    cols: &mut u16,
    rows: &mut u16,
    measured: &mut bool,
    delay_ms: u64,
) -> Option<bool> {
    let started = Instant::now();
    let min_retry_gap = Duration::from_millis(delay_ms.min(400));
    let sleep = tokio::time::sleep(std::time::Duration::from_millis(delay_ms));
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return Some(false),
            msg = from_view.recv() => match msg {
                Some(RemoteMsg::Resize { cols: c, rows: r }) => {
                    *cols = c;
                    *rows = r;
                    *measured = true;
                }
                Some(RemoteMsg::Input(_)) => {
                    if started.elapsed() >= min_retry_gap {
                        return Some(true);
                    }
                }
                None => return None,
            }
        }
    }
}
