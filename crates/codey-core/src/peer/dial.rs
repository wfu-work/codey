//! Client-side dialing, relay fallback, account direct tickets, and pairing lifecycle.

use super::*;

// ---------------------------------------------------------------------------
// Dialing (client side)
// ---------------------------------------------------------------------------

/// Try every address at once and keep the first that gets all the way
/// through `talk` (the handshake and whatever follows), not merely the
/// first to accept a TCP connection: a proxy in TUN mode (Clash, Surge, …)
/// accepts connections to any private address at once, then never answers,
/// and would otherwise win the race against the address that works.
pub(super) async fn dial_with<T, F, Fut>(endpoints: &[Endpoint], talk: F) -> Result<(T, Endpoint)>
where
    F: Fn(TcpStream) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    if endpoints.is_empty() {
        bail!(t("no address to reach the device at"));
    }
    let mut attempts: futures::stream::FuturesUnordered<_> = endpoints
        .iter()
        .cloned()
        .map(|e| {
            let talk = &talk;
            async move {
                let socket = tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect((e.host.as_str(), e.port)))
                    .await
                    .map_err(|_| anyhow!("timed out"))?
                    .map_err(|err| match err.kind() {
                        std::io::ErrorKind::ConnectionRefused => anyhow!("refused"),
                        std::io::ErrorKind::PermissionDenied => anyhow!("blocked"),
                        _ => anyhow!("{err}"),
                    })?;
                configure_tcp(&socket);
                let found = talk(socket).await?;
                anyhow::Ok((found, e))
            }
        })
        .collect();
    let mut errors = Vec::new();
    while let Some(attempt) = attempts.next().await {
        match attempt {
            Ok(found) => return Ok(found),
            Err(err) => errors.push(err),
        }
    }
    // The device's own answer says more than a silent address does.
    let timeout = |e: &anyhow::Error| {
        let text = format!("{e:#}");
        text.contains("timed out") || text.contains(t("the device did not answer"))
    };
    let pos = errors.iter().position(|e| !timeout(e)).unwrap_or(0);
    Err(errors.swap_remove(pos))
}

/// A relay stream as plain bytes (the `codeany.e2e` service is tcp).
fn relay_bytes(ws: nex::WsStream) -> DuplexStream {
    let (app, inner) = tokio::io::duplex(256 * 1024);
    let (mut sink, mut stream) = ws.split();
    let (mut rd, mut wr) = tokio::io::split(inner);
    tokio::spawn(async move {
        let ws_to_app = async move {
            while let Some(Ok(msg)) = stream.next().await {
                let written = match msg {
                    Message::Binary(bytes) => wr.write_all(&bytes).await,
                    Message::Text(text) => wr.write_all(text.as_bytes()).await,
                    Message::Close(_) => break,
                    _ => Ok(()),
                };
                if written.is_err() {
                    break;
                }
            }
            let _ = wr.shutdown().await;
        };
        let app_to_ws = async move {
            let mut buf = vec![0u8; CHUNK];
            loop {
                match rd.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if !matches!(
                            tokio::time::timeout(
                                TRANSPORT_WRITE_TIMEOUT,
                                sink.send(Message::Binary(buf[..n].to_vec().into())),
                            )
                            .await,
                            Ok(Ok(()))
                        ) {
                            return;
                        }
                    }
                }
            }
            let _ = tokio::time::timeout(TRANSPORT_DRAIN_TIMEOUT, sink.send(Message::Close(None))).await;
        };
        tokio::pin!(ws_to_app, app_to_ws);
        tokio::select! {
            // Drop the read half as soon as the local caller closes so the
            // underlying 443 relay WebSocket FD is released immediately.
            _ = &mut app_to_ws => {}
            _ = &mut ws_to_app => {
                let _ = tokio::time::timeout(TRANSPORT_DRAIN_TIMEOUT, &mut app_to_ws).await;
            }
        }
    });
    app
}

/// Open the e2e service of `nex_id` through the relay.
async fn relay_stream(nex_id: &str) -> Result<DuplexStream> {
    let client = crate::remote::client().map_err(|e| anyhow!(e))?;
    let ws = client
        .connect(nex_id, E2E_SERVICE)
        .await
        .map_err(|e| anyhow!(crate::remote::describe_error(&e)))?;
    Ok(relay_bytes(ws))
}

/// How a connection to a paired device went.
#[derive(Clone, Debug)]
pub enum Via {
    Direct(Endpoint),
    Relay,
}

/// A paired session with `peer`, directly when it answers, else through
/// the relay (still end-to-end encrypted).
async fn open_paired(peer: &Peer, allow_relay: bool) -> Result<(DuplexStream, Via)> {
    let remote = parse_public_key(&peer.public_key)?;
    let status = direct_status(&peer.public_key);
    let recently_failed = status.as_ref().is_some_and(|s| s.rtt_ms.is_none() && s.at.elapsed() < DIRECT_RETRY);
    let relay = peer.nex_device_id.as_deref().filter(|_| allow_relay && crate::remote::account().is_some());
    // The relay first when the direct way is the slow one (a tailnet that
    // itself goes through a far relay, say).
    let relay_faster = relay.is_some_and(|id| {
        let direct = status.as_ref().and_then(|s| s.rtt_ms);
        direct.is_some() && !crate::remote::direct_wins(direct, crate::remote::relay_rtt(id))
    });
    let direct = || async {
        let handshake = |socket: TcpStream| {
            let remote = remote.clone();
            async move {
                tokio::time::timeout(HANDSHAKE_TIMEOUT, initiate(socket, MODE_PAIRED, Some(&remote), None))
                    .await
                    .map_err(|_| anyhow!("handshake timed out"))?
            }
        };
        dial_with(&peer.endpoints, handshake).await
    };
    let mut direct_error = None;
    if !((recently_failed || relay_faster) && relay.is_some()) {
        match direct().await {
            Ok((stream, endpoint)) => return Ok((stream, Via::Direct(endpoint))),
            Err(err) => direct_error = Some(err),
        }
    }
    match relay {
        Some(nex_id) => {
            let opened = async {
                let io = relay_stream(nex_id).await?;
                tokio::time::timeout(HANDSHAKE_TIMEOUT, initiate(io, MODE_PAIRED, Some(&remote), None))
                    .await
                    .map_err(|_| anyhow!("handshake timed out"))?
            }
            .await;
            match opened {
                Ok(stream) => Ok((stream, Via::Relay)),
                // The relay was only the faster of two ways that work.
                Err(err) if relay_faster => match direct().await {
                    Ok((stream, endpoint)) => Ok((stream, Via::Direct(endpoint))),
                    Err(_) => Err(err),
                },
                Err(err) => Err(err),
            }
        }
        None => Err(anyhow!(tf(
            "cannot reach {name} directly ({reason}); both machines need the same Wi-Fi or Tailscale network, or the same account",
            &[
                ("name", peer.display_name()),
                ("reason", direct_error.map(|e| e.to_string()).unwrap_or_else(|| t("no address").into())),
            ],
        ))),
    }
}

/// A WebSocket to `service` on a paired device.
pub async fn connect(peer: &Peer, service: &str) -> Result<(crate::remote::Ws, Via)> {
    let (mut stream, via) = open_paired(peer, true).await?;
    let started = Instant::now();
    exchange(&mut stream, &json!({ "service": service, "hello": invite() })).await?;
    // It answered and serves us: that is fresher than the last measurement,
    // which may have failed while it was starting up.
    if let Via::Direct(endpoint) = &via {
        set_direct(
            &peer.public_key,
            DirectStatus {
                rtt_ms: Some((started.elapsed().as_millis() as u32).max(1)),
                endpoint: Some(endpoint.clone()),
                note: None,
                share: true,
                at: Instant::now(),
            },
        );
    }
    let (ws, _) = tokio_tungstenite::client_async(format!("ws://{}/{service}", peer.id().replace(':', "-")), stream)
        .await
        .context("open the stream")?;
    Ok((Box::new(ws), via))
}

/// Ask a paired device to answer: round trip and whether it shares agents.
async fn ping(peer: &Peer, allow_relay: bool) -> Result<(u32, bool, Via, Value)> {
    let (mut stream, via) = open_paired(peer, allow_relay).await?;
    let started = Instant::now();
    let answer = exchange(&mut stream, &json!({ "ping": true, "hello": invite() })).await?;
    let rtt = started.elapsed().as_millis() as u32;
    Ok((rtt.max(1), answer["share"].as_bool().unwrap_or(false), via, answer))
}

/// Measure the direct way to every paired device, and see whether the ones
/// we wait on have verified us.
pub async fn remeasure() {
    let all = peers();
    let checks = all.into_iter().map(|peer| async move {
        if peer.pending {
            let _ = check(&peer.public_key).await;
            return;
        }
        let direct_only = Peer { nex_device_id: None, ..peer.clone() };
        let status = match ping(&direct_only, false).await {
            Ok((rtt, share, via, answer)) => {
                learn(&peer, &answer);
                DirectStatus {
                    rtt_ms: Some(rtt),
                    endpoint: match via {
                        Via::Direct(e) => Some(e),
                        Via::Relay => None,
                    },
                    note: None,
                    share,
                    at: Instant::now(),
                }
            }
            Err(err) => {
                // Not reachable directly: through the relay it can still
                // tell us its new addresses and whether it shares.
                let mut share = direct_status(&peer.public_key).is_some_and(|s| s.share);
                if peer.nex_device_id.is_some() && crate::remote::account().is_some()
                    && let Ok((_, s, _, answer)) = ping(&peer, true).await {
                        share = s;
                        learn(&peer, &answer);
                    }
                DirectStatus { rtt_ms: None, endpoint: None, note: Some(format!("{err:#}")), share, at: Instant::now() }
            }
        };
        set_direct(&peer.public_key, status);
    });
    futures::future::join_all(checks).await;
}

// ---------------------------------------------------------------------------
// Account devices, directly
// ---------------------------------------------------------------------------

/// The ticket to reach `nex_id` directly: the one held, or a new one from
/// the device itself, through the relay.
async fn ticket_for(nex_id: &str) -> Result<Ticket> {
    if let Some(ticket) = STATE.lock().unwrap().tickets.get(nex_id)
        && Instant::now() < ticket.renew_at {
            return Ok(ticket.clone());
        }
    let io = relay_stream(nex_id).await?;
    let mut stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, initiate(io, MODE_TICKET, None, None))
        .await
        .map_err(|_| anyhow!(t("the device did not answer")))??;
    let answer = tokio::time::timeout(HANDSHAKE_TIMEOUT, exchange(&mut stream, &json!({ "direct": true })))
        .await
        .map_err(|_| anyhow!(t("the device did not answer")))??;
    let bytes = |name: &str| answer[name].as_str().and_then(|text| B64.decode(text).ok());
    let ticket = bytes("ticket").filter(|t| t.len() == TICKET_LEN);
    let key = bytes("key").and_then(|k| <[u8; 32]>::try_from(k).ok());
    let (Some(ticket), Some(key)) = (ticket, key) else {
        bail!("the device sent no ticket");
    };
    let endpoints: Vec<Endpoint> = serde_json::from_value(answer["endpoints"].clone()).unwrap_or_default();
    let endpoints = endpoints
        .into_iter()
        .take(16)
        .filter(|e| {
            e.port > 0
                && !e.host.is_empty()
                && e.host.len() <= 253
                && e.host.chars().all(|c| c.is_ascii_alphanumeric() || ".:_-".contains(c))
        })
        .collect();
    let ttl = answer["ttl"].as_u64().unwrap_or(0).min(TICKET_TTL.as_secs());
    let ticket = Ticket {
        ticket,
        key,
        endpoints,
        // Well before the device stops taking it.
        renew_at: Instant::now() + Duration::from_secs(ttl.saturating_sub(60)),
    };
    STATE.lock().unwrap().tickets.insert(nex_id.to_string(), ticket.clone());
    Ok(ticket)
}

/// A session with an account device over the LAN or the tailnet.
async fn open_account(nex_id: &str) -> Result<(DuplexStream, Endpoint)> {
    let ticket = ticket_for(nex_id).await?;
    let handshake = |socket: TcpStream| {
        let ticket = ticket.clone();
        async move {
            tokio::time::timeout(HANDSHAKE_TIMEOUT, initiate_account(socket, &ticket.ticket, &ticket.key))
                .await
                .map_err(|_| anyhow!("handshake timed out"))?
        }
    };
    let opened = dial_with(&ticket.endpoints, handshake).await;
    if opened.is_err() {
        // It may have restarted or moved to another network: the next try
        // asks it again.
        STATE.lock().unwrap().tickets.remove(nex_id);
    }
    opened
}

fn unreachable(err: &anyhow::Error) -> DirectStatus {
    DirectStatus { rtt_ms: None, endpoint: None, note: Some(format!("{err:#}")), share: false, at: Instant::now() }
}

/// Whether a connection to this account device should try the direct way:
/// not when it just failed to answer there.
pub fn account_direct_due(nex_id: &str) -> bool {
    !direct_status(nex_id).is_some_and(|s| s.rtt_ms.is_none() && s.at.elapsed() < ACCOUNT_RETRY)
}

/// A WebSocket to `service` on an account device, without the relay.
pub async fn connect_account(nex_id: &str, service: &str) -> Result<crate::remote::Ws> {
    let (mut stream, endpoint) = match open_account(nex_id).await {
        Ok(found) => found,
        Err(err) => {
            set_direct(nex_id, unreachable(&err));
            return Err(err);
        }
    };
    let started = Instant::now();
    exchange(&mut stream, &json!({ "service": service })).await?;
    set_direct(
        nex_id,
        DirectStatus {
            rtt_ms: Some((started.elapsed().as_millis() as u32).max(1)),
            endpoint: Some(endpoint),
            note: None,
            share: true,
            at: Instant::now(),
        },
    );
    let (ws, _) = tokio_tungstenite::client_async(format!("ws://{nex_id}/{service}"), stream)
        .await
        .context("open the stream")?;
    Ok(Box::new(ws))
}

/// Measure the direct way to these account devices (the ones online that
/// hand out tickets and are not paired), and forget every other one.
pub async fn measure_account(nex_ids: Vec<String>) {
    {
        let mut state = STATE.lock().unwrap();
        state.tickets.retain(|id, _| nex_ids.contains(id));
        state.direct.retain(|key, _| key.starts_with(PUBLIC_KEY_PREFIX) || nex_ids.contains(key));
    }
    let checks = nex_ids.into_iter().map(|nex_id| async move {
        let measured = async {
            let (mut stream, endpoint) = open_account(&nex_id).await?;
            let started = Instant::now();
            let answer = exchange(&mut stream, &json!({ "ping": true })).await?;
            anyhow::Ok(DirectStatus {
                rtt_ms: Some((started.elapsed().as_millis() as u32).max(1)),
                endpoint: Some(endpoint),
                note: None,
                share: answer["share"].as_bool().unwrap_or(false),
                at: Instant::now(),
            })
        };
        let status = match tokio::time::timeout(Duration::from_secs(12), measured).await {
            Ok(Ok(status)) => status,
            Ok(Err(err)) => unreachable(&err),
            Err(_) => unreachable(&anyhow!("timed out")),
        };
        set_direct(&nex_id, status);
    });
    futures::future::join_all(checks).await;
}

pub(super) fn learn(peer: &Peer, answer: &Value) {
    if let Some(invite) = answer["invite"].as_str().and_then(|i| parse_invite(i).ok())
        && invite.public_key == peer.public_key {
            refresh_peer(&invite);
        }
}

// ---------------------------------------------------------------------------
// Pairing
// ---------------------------------------------------------------------------

/// The answer on the connecting device: whom it asked, and the security
/// code both screens show, while it waits to be accepted there.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Offer {
    pub name: String,
    pub public_key: String,
    pub code: String,
}

/// Start connecting to the device whose authorization code this is.
pub async fn pair_with_code(code: String) -> Result<Offer> {
    let invite = parse_invite(&code)?;
    pair(invite).await
}

/// Start connecting to one of the account's devices: its authorization code
/// comes through the relay. A code swapped on the way would show a
/// different connection code there, so the relay cannot slip in.
pub async fn pair_with_device(nex_id: String) -> Result<Offer> {
    let io = relay_stream(&nex_id).await?;
    let mut stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, initiate(io, MODE_INVITE, None, None))
        .await
        .map_err(|_| anyhow!(t("the device did not answer")))??;
    let answer = exchange(&mut stream, &json!({ "invite": true })).await?;
    let invite = answer["invite"].as_str().ok_or_else(|| anyhow!(t("the device sent no authorization code")))?;
    let mut invite = parse_invite(invite)?;
    invite.nex_device_id.get_or_insert(nex_id);
    pair(invite).await
}

async fn pair(invite: Invite) -> Result<Offer> {
    if invite.public_key == public_key() {
        bail!(t("that is this device's own authorization code; paste the other device's"));
    }
    let secret = invite.pair_secret.clone().ok_or_else(|| anyhow!(t("this authorization code cannot be used to connect")))?;
    let psk = pairing_psk(&secret);
    let remote = parse_public_key(&invite.public_key)?;
    let request = json!({ "pair": { "name": crate::remote::this_name(), "invite": self::invite() } });
    let mut errors = Vec::new();
    let mut sent = false;
    let ask = |socket: TcpStream| send_request(socket, &remote, psk, &request);
    match dial_with(&invite.endpoints, ask).await {
        Ok(_) => sent = true,
        // Reached it, and it turned the request down: the code is no
        // longer in force (expired, or a newer one was copied).
        Err(err) if format!("{err:#}").contains(t("the device refused the authorization code; copy it again")) => {
            errors.push(tf(
                "{name} did not accept this authorization code: it lasts 10 minutes and only the newest one works. Copy a new one there. ({err})",
                &[("name", invite.name.clone()), ("err", format!("{err:#}"))],
            ))
        }
        // Nothing answered directly: no address works from here.
        Err(err) => errors.push(tf(
            "cannot reach {name} directly ({reason}); both machines need the same Wi-Fi or Tailscale network, or the same account",
            &[("name", invite.name.clone()), ("reason", format!("{err:#}"))],
        )),
    }
    if !sent
        && let (Some(nex_id), Some(_)) = (&invite.nex_device_id, crate::remote::account()) {
            match relay_stream(nex_id).await {
                Ok(io) => match send_request(io, &remote, psk, &request).await {
                    Ok(()) => sent = true,
                    Err(err) => errors.push(format!("{err:#}")),
                },
                Err(err) => errors.push(format!("{err:#}")),
            }
        }
    if !sent {
        bail!(
            "{}",
            errors.pop().unwrap_or_else(|| tf(
                "cannot reach {name}; both machines need the same Wi-Fi or Tailscale network, or the same account",
                &[("name", invite.name.clone())],
            ))
        );
    }
    let public_key = invite.public_key.clone();
    let name = invite.name.clone();
    with_file(|file| {
        let existing = file.peers.iter().find(|p| p.public_key == public_key).cloned();
        file.peers.retain(|p| p.public_key != public_key);
        file.peers.push(Peer {
            public_key: public_key.clone(),
            name: invite.name.clone(),
            endpoints: invite.endpoints.clone(),
            nex_device_id: invite.nex_device_id.clone(),
            added_at: existing.as_ref().map(|p| p.added_at).unwrap_or_else(crate::threads::now_secs),
            pending: true,
            alias: existing.and_then(|p| p.alias),
        });
    });
    Ok(Offer { code: pairing_code(&self::public_key(), &public_key), name, public_key })
}

async fn send_request<S>(io: S, remote: &[u8], psk: [u8; 32], request: &Value) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, initiate(io, MODE_REQUEST, Some(remote), Some(psk)))
        .await
        .map_err(|_| anyhow!(t("the device did not answer")))?
        .map_err(|_| anyhow!(t("the device refused the authorization code; copy it again")))?;
    exchange(&mut stream, request).await.map(|_| ())
}

/// Whether the device we asked has accepted us; marks it connected if so.
pub async fn check(public_key: &str) -> Result<bool> {
    let Some(peer) = peers().into_iter().find(|p| p.public_key == public_key) else {
        return Ok(false);
    };
    if !peer.pending {
        return Ok(true);
    }
    let (mut stream, _) = match open_paired(&Peer { pending: false, ..peer.clone() }, true).await {
        Ok(found) => found,
        Err(_) => return Ok(false),
    };
    match exchange(&mut stream, &json!({ "check": true, "hello": invite() })).await {
        Ok(answer) => {
            with_file(|file| {
                for p in file.peers.iter_mut().filter(|p| p.public_key == public_key) {
                    p.pending = false;
                }
            });
            learn(&peer, &answer);
            crate::remote::restart_host();
            Ok(true)
        }
        Err(_) => Ok(false),
    }
}

/// Accept the device asking to connect with `public_key`; its name.
pub fn accept(public_key: &str) -> Option<String> {
    let request = STATE.lock().unwrap().requests.iter().find(|r| r.public_key == public_key).cloned()?;
    Some(trust(request))
}

/// Trust a device that asked to connect; its name.
fn trust(request: Request) -> String {
    let invite = request.invite.clone();
    with_file(|file| {
        let existing = file.peers.iter().find(|p| p.public_key == invite.public_key).cloned();
        file.peers.retain(|p| p.public_key != invite.public_key);
        file.peers.push(Peer {
            public_key: invite.public_key.clone(),
            name: request.name.clone(),
            endpoints: invite.endpoints.clone(),
            nex_device_id: invite.nex_device_id.clone(),
            added_at: crate::threads::now_secs(),
            pending: false,
            alias: existing.and_then(|p| p.alias),
        });
    });
    STATE.lock().unwrap().requests.retain(|r| r.public_key != request.public_key);
    crate::remote::restart_host();
    request.name
}

pub fn decline(public_key: &str) {
    STATE.lock().unwrap().requests.retain(|r| r.public_key != public_key);
}

/// Forget a paired device (or give up waiting on one).
pub fn remove(public_key: &str) {
    with_file(|file| {
        file.peers.retain(|p| p.public_key != public_key);
        if !file.peers.iter().any(|p| !p.pending) {
            file.strict = false;
        }
    });
    STATE.lock().unwrap().direct.remove(public_key);
    crate::remote::restart_host();
}
