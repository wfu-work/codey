//! X25519 keys, pairing/security codes, direct account tickets, invite parsing,
//! and Noise protocol session transport.

use super::*;

// ---------------------------------------------------------------------------
// Keys, codes, ids
// ---------------------------------------------------------------------------

/// The raw 32 bytes of a `nexpk1.…` key.
pub fn parse_public_key(key: &str) -> Result<Vec<u8>> {
    let body = key
        .trim()
        .strip_prefix(PUBLIC_KEY_PREFIX)
        .ok_or_else(|| anyhow!("a public key starts with '{PUBLIC_KEY_PREFIX}'"))?;
    let raw = B64.decode(body).map_err(|_| anyhow!("not a valid public key"))?;
    if raw.len() != 32 {
        bail!("not a valid public key");
    }
    Ok(raw)
}

pub(super) fn key_text(raw: &[u8]) -> String {
    format!("{PUBLIC_KEY_PREFIX}{}", B64.encode(raw))
}

pub fn public_key() -> String {
    IDENTITY.public_key.clone()
}

fn code_chars(digest: &[u8], n: usize) -> String {
    digest[..n].iter().map(|b| CODE_ALPHABET[(*b % 32) as usize] as char).collect()
}

/// A short, human-comparable fingerprint of a public key: `ABCD-EFGH-…`.
// Not shown in Settings any more; kept for checking a key by eye.
#[allow(dead_code)]
pub fn fingerprint(public_key: &str) -> String {
    let raw = parse_public_key(public_key).unwrap_or_default();
    let digest = Sha256::digest(&raw);
    let chars = code_chars(&digest, 20);
    chars.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

/// The connection code two devices compute from both their keys.
pub fn pairing_code(a: &str, b: &str) -> String {
    let mut keys = [a.trim().to_string(), b.trim().to_string()];
    keys.sort();
    let digest = Sha256::digest(format!("codeany-pairing/v1\n{}\n{}", keys[0], keys[1]).as_bytes());
    let code = code_chars(&digest, 8);
    format!("{}-{}", &code[..4], &code[4..])
}

/// The stable id a paired device has in device lists and threads.
pub fn peer_id(public_key: &str) -> String {
    let digest = Sha256::digest(public_key.trim().as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("peer:{hex}")
}

pub fn is_peer_id(id: &str) -> bool {
    id.starts_with("peer:")
}

pub(super) fn pairing_psk(secret: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    hkdf::Hkdf::<Sha256>::new(None, secret)
        .expand(b"codeany-pairing/v1", &mut out)
        .expect("32 bytes is a valid HKDF length");
    out
}

pub(super) fn random_key() -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    out[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    out
}

pub(super) fn ticket_key(master: &[u8; 32], ticket: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    hkdf::Hkdf::<Sha256>::new(Some(b"codeany-direct/v1"), master)
        .expand(ticket, &mut out)
        .expect("32 bytes is a valid HKDF length");
    out
}

pub(super) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether account devices that are not paired may connect directly.
fn tickets_allowed() -> bool {
    crate::remote::account().is_some() && !strict()
}

/// A ticket for a device the relay vouches for, as the answer it gets.
pub(super) fn issue_ticket() -> Value {
    if !tickets_allowed() {
        return json!({ "error": "this device only accepts end-to-end encrypted devices" });
    }
    let mut ticket = uuid::Uuid::new_v4().as_bytes().to_vec();
    ticket.extend_from_slice(&(unix_now() + TICKET_TTL.as_secs()).to_be_bytes());
    let key = ticket_key(&STATE.lock().unwrap().ticket_master, &ticket);
    json!({
        "ok": true,
        "ticket": B64.encode(&ticket),
        "key": B64.encode(key),
        "ttl": TICKET_TTL.as_secs(),
        "endpoints": local_endpoints(),
    })
}

/// The key of a ticket this device handed out and that still works.
pub(super) fn redeem_ticket(ticket: &[u8]) -> Result<[u8; 32]> {
    if ticket.len() != TICKET_LEN || !tickets_allowed() {
        bail!("no ticket is accepted");
    }
    let expires = u64::from_be_bytes(ticket[16..].try_into().expect("8 bytes"));
    if expires <= unix_now() {
        bail!("the ticket expired");
    }
    Ok(ticket_key(&STATE.lock().unwrap().ticket_master, ticket))
}

/// Void every ticket, handed out or held: the account changed.
pub fn reset_tickets() {
    let mut state = STATE.lock().unwrap();
    state.ticket_master = random_key();
    state.tickets.clear();
    state.direct.retain(|key, _| key.starts_with(PUBLIC_KEY_PREFIX));
}

/// How long a copied authorization code lets devices ask to connect.
pub const INVITE_TTL: Duration = Duration::from_secs(10 * 60);

/// The secret of the authorization code still in force, if any.
pub(super) fn pair_secret() -> Option<Vec<u8>> {
    let mut state = STATE.lock().unwrap();
    match &state.offer {
        Some((secret, until)) if Instant::now() < *until => Some(secret.clone()),
        Some(_) => {
            state.offer = None;
            None
        }
        None => None,
    }
}

/// How long the last copied authorization code still works.
pub fn invite_expires_in() -> Option<Duration> {
    pair_secret()?;
    let until = STATE.lock().unwrap().offer.as_ref().map(|(_, until)| *until)?;
    Some(until.saturating_duration_since(Instant::now()))
}

// ---------------------------------------------------------------------------
// Authorization codes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(super) struct Invite {
    pub(super) public_key: String,
    pub(super) name: String,
    pub(super) endpoints: Vec<Endpoint>,
    pub(super) nex_device_id: Option<String>,
    pub(super) pair_secret: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct InviteBody {
    pub(super) v: u32,
    #[serde(default)]
    pub(super) name: String,
    pub(super) pk: String,
    #[serde(default)]
    pub(super) eps: Vec<(String, u16, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) dev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) ps: Option<String>,
}

/// The text another Codey pastes (or scans as a QR code) to ask to
/// connect to this one. A fresh authorization code, good for `INVITE_TTL`.
/// It replaces the last one: only the newest code lets a device ask.
pub fn new_invite() -> String {
    let secret: Vec<u8> = uuid::Uuid::new_v4().as_bytes().to_vec();
    STATE.lock().unwrap().offer = Some((secret.clone(), Instant::now() + INVITE_TTL));
    invite_with(Some(secret))
}

/// This device as other devices should know it (name, key, addresses),
/// without a secret: it cannot be used to ask to connect.
pub fn invite() -> String {
    invite_with(None)
}

fn invite_with(secret: Option<Vec<u8>>) -> String {
    let body = InviteBody {
        v: 1,
        name: crate::remote::this_name(),
        pk: public_key(),
        eps: local_endpoints()
            .into_iter()
            .map(|e| (e.host, e.port, kind_text(e.kind).into()))
            .collect(),
        dev: crate::remote::account().map(|(_, id)| id),
        ps: secret.map(|s| B64.encode(s)),
    };
    format!("{INVITE_PREFIX}{}", B64.encode(serde_json::to_vec(&body).unwrap_or_default()))
}

fn kind_text(kind: NetKind) -> &'static str {
    match kind {
        NetKind::Lan => "lan",
        NetKind::Tailscale => "tailscale",
        NetKind::Custom => "custom",
    }
}

pub(super) fn parse_invite(raw: &str) -> Result<Invite> {
    let text: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if text.starts_with("termany1.") {
        bail!(t("that is a Termany authorization code; paste the one from Codey on the other machine"));
    }
    let body = text
        .strip_prefix(INVITE_PREFIX)
        .ok_or_else(|| anyhow!(t("that is not a Codey authorization code")))?;
    let bytes = B64.decode(body).map_err(|_| anyhow!(t("this authorization code is damaged; copy it again")))?;
    let body: InviteBody =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!(t("this authorization code is damaged; copy it again")))?;
    if body.v != 1 {
        bail!(t("this authorization code is from a newer Codey; update first"));
    }
    let public_key = key_text(&parse_public_key(&body.pk).map_err(|_| anyhow!(t("this authorization code is damaged")))?);
    let endpoints = body
        .eps
        .into_iter()
        .take(16)
        .filter(|(host, port, _)| {
            *port > 0
                && !host.is_empty()
                && host.len() <= 253
                && host.chars().all(|c| c.is_ascii_alphanumeric() || ".:_-".contains(c))
        })
        .map(|(host, port, kind)| Endpoint {
            host,
            port,
            kind: match kind.as_str() {
                "lan" => NetKind::Lan,
                "tailscale" => NetKind::Tailscale,
                _ => NetKind::Custom,
            },
        })
        .collect();
    let name = body.name.trim().chars().filter(|c| !c.is_control()).take(100).collect::<String>();
    Ok(Invite {
        public_key,
        name: if name.is_empty() { "device".into() } else { name },
        endpoints,
        nex_device_id: body
            .dev
            .filter(|d| !d.is_empty() && d.len() <= 100 && d.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))),
        pair_secret: body.ps.and_then(|s| B64.decode(s).ok()).filter(|s| s.len() >= 16 && s.len() <= 64),
    })
}

// ---------------------------------------------------------------------------
// Noise sessions
// ---------------------------------------------------------------------------

pub(super) async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> std::io::Result<()> {
    w.write_u16(data.len() as u16).await?;
    w.write_all(data).await?;
    w.flush().await
}

pub(super) async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Vec<u8>> {
    let n = r.read_u16().await? as usize;
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

pub(super) fn prologue(mode: u8) -> Vec<u8> {
    let mut p = b"codeany-peer/v1 ".to_vec();
    p.push(mode);
    p
}

pub(super) const TRANSPORT_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const TRANSPORT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const WS_PING_INTERVAL: Duration = Duration::from_secs(30);
pub(super) const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

pub(super) fn configure_tcp(socket: &TcpStream) {
    let _ = socket.set_nodelay(true);
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd as _;
        let enable: libc::c_int = 1;
        // SAFETY: valid file descriptor and c_int option value for SO_KEEPALIVE.
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_KEEPALIVE,
                (&raw const enable).cast::<libc::c_void>(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}

/// Run an established session's transport: plaintext on the returned
/// stream, ciphertext frames on `io`.
pub(super) fn spawn_transport<S>(io: S, transport: snow::StatelessTransportState) -> DuplexStream
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (app, inner) = tokio::io::duplex(256 * 1024);
    let transport = Arc::new(transport);
    let (mut net_rd, mut net_wr) = tokio::io::split(io);
    let (mut in_rd, mut in_wr) = tokio::io::split(inner);
    let t = transport.clone();
    tokio::spawn(async move {
        let net_to_app = async move {
            let mut nonce = 0u64;
            let mut out = vec![0u8; MAX_FRAME];
            while let Ok(frame) = read_frame(&mut net_rd).await {
                let Ok(n) = t.read_message(nonce, &frame, &mut out) else { break };
                nonce += 1;
                if in_wr.write_all(&out[..n]).await.is_err() {
                    break;
                }
            }
            let _ = in_wr.shutdown().await;
        };
        let app_to_net = async move {
            let mut nonce = 0u64;
            let mut buf = vec![0u8; CHUNK];
            let mut out = vec![0u8; MAX_FRAME];
            loop {
                let n = match in_rd.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let Ok(m) = transport.write_message(nonce, &buf[..n], &mut out) else { break };
                nonce += 1;
                if !matches!(
                    tokio::time::timeout(TRANSPORT_WRITE_TIMEOUT, write_frame(&mut net_wr, &out[..m])).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
            let _ = tokio::time::timeout(TRANSPORT_DRAIN_TIMEOUT, net_wr.shutdown()).await;
        };
        tokio::pin!(net_to_app, app_to_net);
        tokio::select! {
            // Once the local side closes and finishes flushing buffered writes,
            // drop the reader half immediately so `io` cannot leak on a half-open peer.
            _ = &mut app_to_net => {}
            _ = &mut net_to_app => {
                let _ = tokio::time::timeout(TRANSPORT_DRAIN_TIMEOUT, &mut app_to_net).await;
            }
        }
    });
    app
}

/// The client half of a handshake; the plaintext stream.
pub(super) async fn initiate<S>(io: S, mode: u8, remote: Option<&[u8]>, psk: Option<[u8; 32]>) -> Result<DuplexStream>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    initiate_as(io, mode, &IDENTITY.private(), remote, psk).await
}

pub(super) async fn initiate_as<S>(
    mut io: S,
    mode: u8,
    private: &[u8],
    remote: Option<&[u8]>,
    psk: Option<[u8; 32]>,
) -> Result<DuplexStream>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let pattern = match mode {
        MODE_PAIRED => PATTERN_PAIRED,
        MODE_REQUEST => PATTERN_REQUEST,
        _ => PATTERN_INVITE,
    };
    let prologue = prologue(mode);
    let mut builder = snow::Builder::new(pattern.parse()?).prologue(&prologue);
    if !matches!(mode, MODE_INVITE | MODE_TICKET) {
        let remote = remote.ok_or_else(|| anyhow!("no key for the other device"))?;
        builder = builder.local_private_key(private).remote_public_key(remote);
    }
    if let Some(psk) = &psk {
        builder = builder.psk(2, psk);
    }
    let mut hs = builder.build_initiator()?;
    let mut buf = vec![0u8; MAX_FRAME];
    io.write_u8(mode).await?;
    let n = hs.write_message(&[], &mut buf)?;
    write_frame(&mut io, &buf[..n]).await?;
    let reply = read_frame(&mut io)
        .await
        .map_err(|_| anyhow!(t("the device closed the connection during the handshake")))?;
    hs.read_message(&reply, &mut buf)
        .map_err(|_| anyhow!(t("the device is not the one paired (its key does not match)")))?;
    Ok(spawn_transport(io, hs.into_stateless_transport_mode()?))
}

/// The client half of a direct connection to an account device.
pub(super) async fn initiate_account<S>(mut io: S, ticket: &[u8], key: &[u8; 32]) -> Result<DuplexStream>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut prologue = prologue(MODE_ACCOUNT);
    prologue.extend_from_slice(ticket);
    let mut hs = snow::Builder::new(PATTERN_ACCOUNT.parse()?)
        .prologue(&prologue)
        .psk(0, key)
        .build_initiator()?;
    let mut buf = vec![0u8; MAX_FRAME];
    io.write_u8(MODE_ACCOUNT).await?;
    write_frame(&mut io, ticket).await?;
    let n = hs.write_message(&[], &mut buf)?;
    write_frame(&mut io, &buf[..n]).await?;
    // A host that restarted, or left the account, no longer knows the
    // ticket and hangs up.
    let reply = read_frame(&mut io).await.map_err(|_| anyhow!("the ticket was refused"))?;
    hs.read_message(&reply, &mut buf).map_err(|_| anyhow!("the ticket was refused"))?;
    Ok(spawn_transport(io, hs.into_stateless_transport_mode()?))
}

/// One JSON line out, one JSON line back.
pub(super) async fn exchange(stream: &mut DuplexStream, request: &Value) -> Result<Value> {
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    let reply = read_line(stream).await?.ok_or_else(|| anyhow!(t("the device closed the connection")))?;
    let reply: Value = serde_json::from_str(&reply)?;
    if let Some(error) = reply["error"].as_str() {
        bail!("{error}");
    }
    Ok(reply)
}

/// One line, byte by byte, so nothing after it is consumed.
pub(super) async fn read_line(stream: &mut DuplexStream) -> Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        if stream.read(&mut byte).await? == 0 {
            return Ok(None);
        }
        if byte[0] == b'\n' {
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
        line.push(byte[0]);
        if line.len() > MAX_LINE {
            bail!("line too long");
        }
    }
}

pub(super) async fn reply(stream: &mut DuplexStream, value: Value) -> Result<()> {
    let mut line = serde_json::to_vec(&value)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    stream.flush().await?;
    Ok(())
}
