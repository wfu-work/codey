//! Host-side Noise TCP listener, service multiplexing, WebSocket keepalive piping,
//! and incoming pairing request handling.

use super::*;

// ---------------------------------------------------------------------------
// The listener (host side)
// ---------------------------------------------------------------------------

/// Start listening for paired devices and pairing requests. Call once.
pub fn start() {
    LazyLock::force(&IDENTITY);
    agl_bridge::runtime().spawn(async {
        let explicit = port_override().or_else(|| configured_port().map(std::num::NonZeroU16::get));
        let wanted = explicit.unwrap_or_else(default_port);
        let listener = match TcpListener::bind(("0.0.0.0", wanted)).await {
            Err(err) if explicit.is_none() => {
                eprintln!("codey: cannot listen on device port {wanted} ({err}); using another");
                TcpListener::bind(("0.0.0.0", 0)).await
            }
            result => result,
        };
        let listener = match listener {
            Ok(listener) => listener,
            Err(err) => {
                let error = format!("TCP {wanted}: {err}");
                eprintln!("codey: cannot listen for paired devices: {error}");
                STATE.lock().unwrap().listen_error = Some(error);
                return;
            }
        };
        let port = listener.local_addr().map(|a| a.port()).ok();
        STATE.lock().unwrap().port = port;
        // A port that changed after the host went online needs a new e2e target.
        crate::remote::restart_host();
        tokio::task::spawn_blocking(|| {
            let name = lookup_tailscale_name();
            STATE.lock().unwrap().tailscale_name = name;
        });
        loop {
            match listener.accept().await {
                Ok((socket, from)) => {
                    tokio::spawn(async move {
                        if let Err(err) = serve(socket, from).await {
                            let text = format!("{err:#}");
                            if !text.contains("early eof") && !text.contains("closed") {
                                eprintln!("codey: paired connection from {from}: {text}");
                            }
                        }
                    });
                }
                Err(err) => {
                    eprintln!("codey: paired-device listener: {err}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    });
    // Measure the ways to every device now and then; confirm pending ones.
    agl_bridge::runtime().spawn(async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            remeasure().await;
            // A device that does not answer may just be starting: look
            // again soon rather than show it offline for long.
            let unanswered = peers().iter().any(|p| {
                p.pending || direct_status(&p.public_key).is_none_or(|s| s.rtt_ms.is_none())
            });
            tokio::time::sleep(Duration::from_secs(if unanswered { 10 } else { 45 })).await;
        }
    });
}

async fn serve(mut socket: TcpStream, from: SocketAddr) -> Result<()> {
    configure_tcp(&socket);
    let accepted = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let mode = socket.read_u8().await?;
        let mut prologue = prologue(mode);
        let (pattern, psk) = match mode {
            MODE_PAIRED => (PATTERN_PAIRED, None),
            // Asking to connect needs the secret of a code still in force.
            MODE_REQUEST => match pair_secret() {
                Some(secret) => (PATTERN_REQUEST, Some(pairing_psk(&secret))),
                None => bail!("no authorization code is in force"),
            },
            // The authorization code only goes to the relay's streams: those
            // reach this port from loopback; LAN neighbours do not.
            MODE_INVITE if from.ip().is_loopback() => (PATTERN_INVITE, None),
            // So does a ticket: the relay only carries streams between
            // devices of one account.
            MODE_TICKET if from.ip().is_loopback() => (PATTERN_INVITE, None),
            MODE_ACCOUNT => {
                let ticket = read_frame(&mut socket).await?;
                let key = redeem_ticket(&ticket)?;
                prologue.extend_from_slice(&ticket);
                (PATTERN_ACCOUNT, Some(key))
            }
            _ => bail!("unexpected greeting"),
        };
        let private = IDENTITY.private();
        let mut builder = snow::Builder::new(pattern.parse()?).prologue(&prologue);
        if matches!(mode, MODE_PAIRED | MODE_REQUEST) {
            builder = builder.local_private_key(&private);
        }
        if let Some(psk) = &psk {
            builder = builder.psk(if mode == MODE_ACCOUNT { 0 } else { 2 }, psk);
        }
        let mut hs = builder.build_responder()?;
        let mut buf = vec![0u8; MAX_FRAME];
        let first = read_frame(&mut socket).await?;
        hs.read_message(&first, &mut buf).context("handshake")?;
        let remote = hs.get_remote_static().map(key_text);
        let n = hs.write_message(&[], &mut buf)?;
        write_frame(&mut socket, &buf[..n]).await?;
        anyhow::Ok((mode, remote, hs.into_stateless_transport_mode()?))
    })
    .await
    .map_err(|_| anyhow!("handshake timed out"))??;
    let (mode, remote, transport) = accepted;
    let mut stream = spawn_transport(socket, transport);
    let line = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_line(&mut stream))
        .await
        .map_err(|_| anyhow!("no request"))??
        .ok_or_else(|| anyhow!("closed before the request"))?;
    let request: Value = serde_json::from_str(&line)?;
    match mode {
        MODE_INVITE => reply(&mut stream, json!({ "ok": true, "invite": new_invite() })).await,
        MODE_TICKET => reply(&mut stream, issue_ticket()).await,
        // The ticket's key got it this far; it is served like a device
        // that came through the relay, only over a shorter way.
        MODE_ACCOUNT => serve_request(stream, request).await,
        MODE_REQUEST => {
            let remote = remote.ok_or_else(|| anyhow!("no key"))?;
            // Waits for someone here to accept it.
            let answer = match accept_request(&remote, &request["pair"]) {
                Ok(()) => json!({ "ok": true }),
                Err(err) => json!({ "error": format!("{err:#}") }),
            };
            reply(&mut stream, answer).await
        }
        _ => {
            let remote = remote.ok_or_else(|| anyhow!("no key"))?;
            let trusted = STATE
                .lock()
                .unwrap()
                .file
                .peers
                .iter()
                .any(|p| !p.pending && p.public_key == remote);
            if !trusted {
                return reply(&mut stream, json!({ "error": "this device is not connected to that one; connect them again" })).await;
            }
            serve_paired(stream, &remote, request).await
        }
    }
}

/// A request from a paired device.
async fn serve_paired(stream: DuplexStream, remote: &str, request: Value) -> Result<()> {
    // It may tell us how to reach it now; keep its addresses current.
    if let Some(hello) = request.get("hello").and_then(|h| h.as_str())
        && let Ok(invite) = parse_invite(hello)
            && invite.public_key == remote {
                refresh_peer(&invite);
            }
    serve_request(stream, request).await
}

/// Answer a device that may use this one: a ping, or one of the services.
async fn serve_request(mut stream: DuplexStream, request: Value) -> Result<()> {
    if request["check"].as_bool() == Some(true) || request["ping"].as_bool() == Some(true) {
        let share = crate::remote::hosting();
        return reply(
            &mut stream,
            json!({ "ok": true, "share": share, "name": crate::remote::this_name(), "invite": invite() }),
        )
        .await;
    }
    let Some(service) = request["service"].as_str() else {
        return reply(&mut stream, json!({ "error": "unknown request" })).await;
    };
    if !crate::remote::hosting() {
        return reply(&mut stream, json!({ "error": "that machine's Codey is not sharing its agents" })).await;
    }
    let target = match service {
        "agl" => agl_bridge::local_endpoint().await.map(|e| e.url()),
        "codey" | "codeany" => crate::sync::server_url().await,
        crate::pty_host::SERVICE | "codeany.pty" => crate::pty_host::server_url().await,
        crate::browser_host::SERVICE | "codeany.browser" => crate::browser_host::server_url().await,
        other => Err(anyhow!("unknown service '{other}'")),
    };
    let target = match target {
        Ok(url) => url,
        Err(err) => return reply(&mut stream, json!({ "error": format!("{err:#}") })).await,
    };
    let (local, _) = match tokio_tungstenite::connect_async(target.as_str()).await {
        Ok(ws) => ws,
        Err(err) => return reply(&mut stream, json!({ "error": format!("local service unavailable: {err}") })).await,
    };
    reply(&mut stream, json!({ "ok": true })).await?;
    let ws = tokio_tungstenite::accept_async(stream).await?;
    pipe_ws_keepalive(ws, local, WS_PING_INTERVAL, WS_IDLE_TIMEOUT).await;
    Ok(())
}

/// Pipe a remote WebSocket to a local service WebSocket while probing the
/// remote leg with periodic pings so half-open peers do not leak local
/// service sockets (`agl`, `codey`, `pty`) or remote tunnels forever.
pub(super) async fn pipe_ws_keepalive<A, B>(
    remote: tokio_tungstenite::WebSocketStream<A>,
    local: tokio_tungstenite::WebSocketStream<B>,
    ping_interval: Duration,
    idle_timeout: Duration,
) where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let (mut remote_tx, mut remote_rx) = remote.split();
    let (mut local_tx, mut local_rx) = local.split();
    let (remote_out_tx, mut remote_out_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();

    let remote_writer = async {
        while let Some(msg) = remote_out_rx.recv().await {
            if !matches!(
                tokio::time::timeout(TRANSPORT_WRITE_TIMEOUT, remote_tx.send(msg)).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    };

    let local_to_remote = async {
        while let Some(Ok(msg)) = local_rx.next().await {
            match msg {
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                data => {
                    if remote_out_tx.send(data).is_err() {
                        break;
                    }
                }
            }
        }
    };

    let remote_reader = async {
        let mut ticker = tokio::time::interval(ping_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        let mut last_seen = Instant::now();
        loop {
            tokio::select! {
                item = remote_rx.next() => {
                    let Some(Ok(msg)) = item else { break };
                    last_seen = Instant::now();
                    match msg {
                        Message::Close(_) => break,
                        Message::Ping(data) => {
                            if remote_out_tx.send(Message::Pong(data)).is_err() {
                                break;
                            }
                        }
                        Message::Pong(_) | Message::Frame(_) => {}
                        data => {
                            if !matches!(
                                tokio::time::timeout(TRANSPORT_WRITE_TIMEOUT, local_tx.send(data)).await,
                                Ok(Ok(()))
                            ) {
                                break;
                            }
                        }
                    }
                }
                _ = ticker.tick() => {
                    if last_seen.elapsed() >= idle_timeout {
                        break;
                    }
                    if remote_out_tx.send(Message::Ping(Vec::new().into())).is_err() {
                        break;
                    }
                }
            }
        }
    };

    tokio::select! {
        _ = remote_writer => {}
        _ = local_to_remote => {}
        _ = remote_reader => {}
    }
    let _ = tokio::time::timeout(TRANSPORT_DRAIN_TIMEOUT, remote_tx.send(Message::Close(None))).await;
    let _ = tokio::time::timeout(TRANSPORT_DRAIN_TIMEOUT, local_tx.send(Message::Close(None))).await;
}

/// A pairing request, authenticated by the secret in our authorization code.
pub(super) fn accept_request(remote: &str, pair: &Value) -> Result<()> {
    let invite = pair["invite"].as_str().ok_or_else(|| anyhow!("the request is incomplete"))?;
    let invite = parse_invite(invite)?;
    if invite.public_key != remote {
        bail!("the request does not match its sender");
    }
    let mut state = STATE.lock().unwrap();
    state.requests.retain(|r| r.public_key != remote);
    if state.requests.len() >= MAX_REQUESTS {
        bail!(t("too many pending requests; try again in a few minutes"));
    }
    let name = pair["name"].as_str().map(clean_name).filter(|n| !n.is_empty()).unwrap_or_else(|| invite.name.clone());
    state.requests.push(Request { name, public_key: remote.to_string(), invite });
    Ok(())
}

pub(super) fn refresh_peer(invite: &Invite) {
    let changed = {
        let state = STATE.lock().unwrap();
        state.file.peers.iter().any(|p| {
            p.public_key == invite.public_key
                && (p.name != invite.name
                    || (!invite.endpoints.is_empty() && p.endpoints != invite.endpoints)
                    || (invite.nex_device_id.is_some() && p.nex_device_id != invite.nex_device_id))
        })
    };
    if changed {
        with_file(|file| {
            for p in file.peers.iter_mut().filter(|p| p.public_key == invite.public_key) {
                p.name = invite.name.clone();
                if !invite.endpoints.is_empty() {
                    p.endpoints = invite.endpoints.clone();
                }
                if invite.nex_device_id.is_some() {
                    p.nex_device_id = invite.nex_device_id.clone();
                }
            }
        });
    }
}
