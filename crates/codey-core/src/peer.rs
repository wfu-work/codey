//! Paired devices: end-to-end encrypted links between this Codey and the
//! user's other machines, with keys only those machines ever hold.
//!
//! Each Codey has an X25519 identity (`~/.codey/nex-identity.json`, 0600).
//! Two of them pair the way Termany's devices do:
//!
//! ```text
//!   device A (connects)                       device B (is connected to)
//!   "Connect a device" → paste B's            shows its authorization code
//!   authorization code (or scan its           (or its QR code)
//!   QR code) → asks to connect ..........→   "A asks to connect" → Accept
//!   "Connected to B"                    ←.... B now trusts A's key
//! ```
//!
//! The authorization code carries B's public key, its LAN / Tailscale
//! addresses and a secret that only lets a device *ask* to connect: nothing
//! is trusted until someone at B accepts. Both sides show a security code
//! derived from both public keys, so a request swapped on the way shows a
//! different code on each screen, for whoever wants to compare them.
//!
//! Every link is a [Noise](https://noiseprotocol.org) session over TCP:
//! `IK` between paired devices (both static keys authenticated, ephemeral
//! keys for forward secrecy), `IKpsk2` for a pairing request (the secret from
//! the authorization code as PSK). The same listener serves LAN / tailnet
//! connections and, through the `codeany.e2e` relay service, connections the
//! nex relay carries — it then only ever sees ciphertext.
//!
//! After the handshake the client sends one JSON line (`{"service":"agl"}`,
//! `{"ping":true}`, …), the host answers one, and a service request then
//! carries a WebSocket both ways.
//!
//! Devices of one account that are not paired get a direct link too, the
//! way Termany's `nex.direct` does it. The relay stays the source of trust:
//!
//! ```text
//!   client                       relay                        host
//!     | -- "codeany.e2e" stream --> | -------------------------> |
//!     | <-- ticket, key, addresses  | <------------------------- |
//!     | ===== Noise NNpsk0 to 192.168.x / 100.x (no relay) ====> |
//! ```
//!
//! The relay only carries a stream between devices of one account, so a
//! device that gets a ticket is in the account. The ticket lasts
//! `TICKET_TTL` and is renewed through the relay, which a device removed
//! from the account can no longer do. The key passes through the relay, as
//! everything does between devices that are not paired; pairing two devices
//! keeps the relay out of it.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use futures::{SinkExt as _, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::tungstenite::Message;

use crate::agl_bridge;
use crate::i18n::{t, tf};

/// Prefix of a shareable public key (base64url, 32 bytes), as in nex.
pub const PUBLIC_KEY_PREFIX: &str = "nexpk1.";
const INVITE_PREFIX: &str = "codeany1.";
/// Where Codey listens for paired devices unless told otherwise; the dev
/// build (`~/.codey-dev`) uses the next port so both can run.
pub const DEFAULT_PORT: u16 = 47430;
/// The relay service that carries this protocol for paired devices.
pub const E2E_SERVICE: &str = "codeany.e2e";

const PATTERN_PAIRED: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
const PATTERN_REQUEST: &str = "Noise_IKpsk2_25519_ChaChaPoly_SHA256";
const PATTERN_INVITE: &str = "Noise_NN_25519_ChaChaPoly_SHA256";
const MODE_PAIRED: u8 = b'K';
const MODE_REQUEST: u8 = b'Q';
/// Asks for the authorization code; only over the relay (loopback here).
const MODE_INVITE: u8 = b'I';
/// Asks for a ticket to connect directly; only over the relay (loopback
/// here), which has checked that both devices are in one account.
const MODE_TICKET: u8 = b'T';
/// A direct connection from a device of the account, with its ticket.
const MODE_ACCOUNT: u8 = b'A';
const PATTERN_ACCOUNT: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
/// The relay service that says this device hands out tickets.
pub const DIRECT_SERVICE: &str = "codeany.direct";
/// 16 random bytes, then when it expires (unix seconds, big endian).
const TICKET_LEN: usize = 24;
/// How long a ticket lets an account device connect directly before it
/// has to ask the relay for the next one.
const TICKET_TTL: Duration = Duration::from_secs(15 * 60);

const MAX_FRAME: usize = 65_535;
const CHUNK: usize = 16 * 1024;
const MAX_LINE: usize = 64 * 1024;
const MAX_REQUESTS: usize = 20;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const DIAL_TIMEOUT: Duration = Duration::from_millis(1500);
/// A device that did not answer directly is not tried again for this long
/// before a connection falls back to the relay.
const DIRECT_RETRY: Duration = Duration::from_secs(30);
/// The same for an account device that is not paired. Longer than the
/// pause between measurements, so those find it again, not a connection
/// that someone waits on.
pub const ACCOUNT_RETRY: Duration = Duration::from_secs(60);
/// No 0/O, 1/I: the code is read off one screen and typed into another.
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

// ---------------------------------------------------------------------------
// Identity and saved state
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    /// `nexpk1.…`: safe to show and share.
    public_key: String,
    /// base64url raw X25519 private key.
    private_key: String,
}

impl Identity {
    fn private(&self) -> Vec<u8> {
        B64.decode(&self.private_key).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetKind {
    Lan,
    Tailscale,
    Custom,
}

impl NetKind {
    pub fn label(self) -> &'static str {
        match self {
            NetKind::Lan => "LAN",
            NetKind::Tailscale => "Tailscale",
            NetKind::Custom => "Direct",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub kind: NetKind,
}

/// A device paired with this one.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub public_key: String,
    /// Its own name, as it last told us.
    pub name: String,
    #[serde(default)]
    pub endpoints: Vec<Endpoint>,
    /// Its id on the nex relay, when it was signed in.
    #[serde(default)]
    pub nex_device_id: Option<String>,
    #[serde(default)]
    pub added_at: u64,
    /// We asked it to connect and it has not verified us yet: not trusted
    /// here until it has.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// What the user renamed it to here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

impl Peer {
    /// The id it has in device lists and in threads that run on it.
    pub fn id(&self) -> String {
        peer_id(&self.public_key)
    }

    pub fn display_name(&self) -> String {
        self.alias.clone().unwrap_or_else(|| self.name.clone())
    }

    /// Whether `device` (a peer id or nex device id) names this peer.
    pub fn is(&self, device: &str) -> bool {
        self.id() == device || self.nex_device_id.as_deref() == Some(device)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PeersFile {
    #[serde(default)]
    peers: Vec<Peer>,
    /// Only paired devices may use this machine, even through the account.
    #[serde(default)]
    strict: bool,
    /// Before codes expired, one secret served every authorization code.
    /// Kept so old files still read; no longer honoured.
    #[serde(default, skip_serializing)]
    #[allow(dead_code)]
    pair_secret: Option<String>,
    /// Names given here to account devices (relay id → name).
    #[serde(default)]
    aliases: HashMap<String, String>,
    /// This device's name while signed out.
    #[serde(default)]
    device_name: Option<String>,
    /// Let other devices run agents and read threads here.
    #[serde(default)]
    share: Option<bool>,
    /// Device ids known to run the standalone Codey server (script-connected).
    #[serde(default)]
    servers: std::collections::HashSet<String>,
}

/// A device asking to connect, until it is accepted or declined here.
#[derive(Clone, Debug)]
pub struct Request {
    pub name: String,
    pub public_key: String,
    invite: Invite,
}

impl Request {
    /// The security code both screens show for this link.
    pub fn code(&self) -> String {
        pairing_code(&public_key(), &self.public_key)
    }
}

/// What an account device gave us to reach it directly.
#[derive(Clone)]
struct Ticket {
    ticket: Vec<u8>,
    key: [u8; 32],
    endpoints: Vec<Endpoint>,
    /// When to ask for the next one.
    renew_at: Instant,
}

/// How a device answers directly right now.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DirectStatus {
    /// Round trip once connected, like a ping.
    pub rtt_ms: Option<u32>,
    /// The address that answered.
    pub endpoint: Option<Endpoint>,
    /// Why no address answers, when none does.
    pub note: Option<String>,
    /// Whether it shares its agents, as it says.
    pub share: bool,
    #[serde(skip, default = "Instant::now")]
    pub at: Instant,
}

/// Encapsulated runtime state for paired devices, pending requests, direct
/// connection measurements, and ephemeral tickets/invites.
/// Can be instantiated standalone in unit tests via [`PeerState::new_in_memory`].
pub struct PeerState {
    file: PeersFile,
    requests: Vec<Request>,
    /// The port the listener got.
    port: Option<u16>,
    listen_error: Option<String>,
    tailscale_name: Option<String>,
    /// By public key for a paired device, by relay id for an account device.
    direct: HashMap<String, DirectStatus>,
    /// Tickets of account devices, by relay id.
    tickets: HashMap<String, Ticket>,
    /// What this device's own tickets are derived from. Never saved: a
    /// restart, or leaving the account, voids every ticket handed out.
    ticket_master: [u8; 32],
    /// The secret of the last authorization code copied, and when it stops
    /// working. Kept in memory only: a restart voids it too.
    offer: Option<(Vec<u8>, Instant)>,
}

impl PeerState {
    pub fn new_in_memory() -> Self {
        Self {
            file: PeersFile::default(),
            requests: Vec::new(),
            port: None,
            listen_error: None,
            tailscale_name: None,
            direct: HashMap::new(),
            tickets: HashMap::new(),
            ticket_master: random_key(),
            offer: None,
        }
    }

    pub fn peers(&self) -> &[Peer] {
        &self.file.peers
    }

    pub fn find_verified(&self, device: &str) -> Option<&Peer> {
        self.file.peers.iter().find(|p| !p.pending && p.is(device))
    }

    pub fn strict(&self) -> bool {
        self.file.strict
    }

    pub fn set_strict_in_memory(&mut self, strict: bool) {
        self.file.strict = strict && self.file.peers.iter().any(|p| !p.pending);
    }

    pub fn reset_tickets(&mut self) {
        self.ticket_master = random_key();
        self.tickets.clear();
        self.direct.retain(|key, _| key.starts_with(PUBLIC_KEY_PREFIX));
    }

    pub fn record_direct(&mut self, key: String, status: DirectStatus) {
        self.direct.insert(key, status);
    }

    pub fn direct_status(&self, key: &str) -> Option<&DirectStatus> {
        self.direct.get(key)
    }

    pub fn pending_requests(&self) -> &[Request] {
        &self.requests
    }

    pub fn issue_invite_secret(&mut self, secret: Vec<u8>, ttl: Duration) {
        self.offer = Some((secret, Instant::now() + ttl));
    }

    pub fn active_invite_secret(&mut self) -> Option<Vec<u8>> {
        match &self.offer {
            Some((secret, until)) if Instant::now() < *until => Some(secret.clone()),
            Some(_) => {
                self.offer = None;
                None
            }
            None => None,
        }
    }
}

static STATE: LazyLock<Mutex<PeerState>> = LazyLock::new(|| {
    Mutex::new(PeerState {
        file: read_file(&peers_path()),
        requests: Vec::new(),
        port: None,
        listen_error: None,
        tailscale_name: None,
        direct: HashMap::new(),
        tickets: HashMap::new(),
        ticket_master: random_key(),
        offer: None,
    })
});

static IDENTITY: LazyLock<Identity> = LazyLock::new(load_identity);

fn identity_path() -> PathBuf {
    crate::paths::home().join("nex-identity.json")
}

fn peers_path() -> PathBuf {
    crate::paths::home().join("nex-peers.json")
}

fn read_file(path: &std::path::Path) -> PeersFile {
    let mut file: PeersFile = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    file.peers.retain(|p| parse_public_key(&p.public_key).is_ok());
    if file.peers.is_empty() {
        file.strict = false;
    }
    file
}

/// Write `value` readable by this user only, atomically.
pub fn write_secret(path: &std::path::Path, value: &impl Serialize) -> Result<()> {
    use std::io::Write as _;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(&tmp)?.write_all(serde_json::to_string_pretty(value)?.as_bytes())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn load_identity() -> Identity {
    let path = identity_path();
    if let Some(saved) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Identity>(&text).ok())
        .filter(|id| parse_public_key(&id.public_key).is_ok() && id.private().len() == 32)
    {
        return saved;
    }
    let keypair = snow::Builder::new(PATTERN_PAIRED.parse().expect("noise pattern"))
        .generate_keypair()
        .expect("generate an X25519 key pair");
    let identity = Identity {
        public_key: format!("{PUBLIC_KEY_PREFIX}{}", B64.encode(&keypair.public)),
        private_key: B64.encode(&keypair.private),
    };
    if let Err(err) = write_secret(&path, &identity) {
        eprintln!("codey: cannot save the device identity: {err:#}");
    }
    identity
}

fn with_file<T>(f: impl FnOnce(&mut PeersFile) -> T) -> T {
    let mut state = STATE.lock().unwrap();
    let out = f(&mut state.file);
    if let Err(err) = write_secret(&peers_path(), &state.file) {
        eprintln!("codey: cannot save paired devices: {err:#}");
    }
    out
}

// ---------------------------------------------------------------------------
// Reading the state
// ---------------------------------------------------------------------------

pub fn peers() -> Vec<Peer> {
    STATE.lock().unwrap().file.peers.clone()
}

/// The paired (verified) device `device` names: a peer id or nex id.
pub fn find(device: &str) -> Option<Peer> {
    STATE.lock().unwrap().file.peers.iter().find(|p| !p.pending && p.is(device)).cloned()
}

/// Remember which account device a code-connected one is, so the two show
/// as one and its connections stay end-to-end encrypted.
pub fn link_nex(public_key: &str, nex_id: &str) {
    let known = STATE
        .lock()
        .unwrap()
        .file
        .peers
        .iter()
        .any(|p| p.public_key == public_key && p.nex_device_id.as_deref() != Some(nex_id));
    if known {
        with_file(|file| {
            for p in file.peers.iter_mut().filter(|p| p.public_key == public_key) {
                p.nex_device_id = Some(nex_id.to_string());
            }
        });
    }
}

pub fn requests() -> Vec<Request> {
    STATE.lock().unwrap().requests.clone()
}

pub fn strict() -> bool {
    STATE.lock().unwrap().file.strict
}

pub fn set_strict(strict: bool) {
    with_file(|file| file.strict = strict && file.peers.iter().any(|p| !p.pending));
    crate::remote::restart_host();
}

pub fn share() -> Option<bool> {
    STATE.lock().unwrap().file.share
}

/// Activate an unconfigured server for account devices. Report a change so
/// its host can publish the services on the relay without cycling a live
/// connection on every enrollment retry.
pub fn enable_sharing_if_unset() -> Result<bool> {
    let mut state = STATE.lock().unwrap();
    if state.file.strict || state.file.share == Some(false) {
        bail!("this server's sharing settings do not allow access by account devices");
    }
    if state.file.share == Some(true) {
        return Ok(false);
    }
    state.file.share = Some(true);
    if let Err(err) = write_secret(&peers_path(), &state.file) {
        state.file.share = None;
        return Err(err);
    }
    Ok(true)
}

pub fn set_share(on: bool) {
    with_file(|file| file.share = Some(on));
}

pub fn saved_name() -> Option<String> {
    STATE.lock().unwrap().file.device_name.clone()
}

pub fn set_saved_name(name: &str) {
    let name = clean_name(name);
    with_file(|file| file.device_name = (!name.is_empty()).then_some(name));
}

pub fn alias(nex_id: &str) -> Option<String> {
    STATE.lock().unwrap().file.aliases.get(nex_id).cloned()
}

pub fn is_known_server(id: &str) -> bool {
    STATE.lock().unwrap().file.servers.contains(id)
}

pub fn mark_server(id: &str) {
    if STATE.lock().unwrap().file.servers.contains(id) {
        return;
    }
    with_file(|file| {
        file.servers.insert(id.to_string());
    });
}

pub fn forget_server(id: &str) {
    if !STATE.lock().unwrap().file.servers.contains(id) {
        return;
    }
    with_file(|file| {
        file.servers.remove(id);
    });
}

/// Name another device here only; an empty name restores its own.
pub fn rename(device: &str, name: &str) {
    let name = clean_name(name);
    with_file(|file| {
        let mut found = false;
        for peer in file.peers.iter_mut().filter(|p| p.is(device)) {
            peer.alias = (!name.is_empty()).then(|| name.clone());
            found = true;
        }
        if !is_peer_id(device) || !found {
            if name.is_empty() {
                file.aliases.remove(device);
            } else {
                file.aliases.insert(device.to_string(), name.clone());
            }
        }
    });
}

fn clean_name(name: &str) -> String {
    name.trim().chars().filter(|c| !c.is_control()).take(100).collect()
}

pub fn direct_status(public_key: &str) -> Option<DirectStatus> {
    STATE.lock().unwrap().direct.get(public_key).cloned()
}

fn set_direct(public_key: &str, status: DirectStatus) {
    STATE.lock().unwrap().direct.insert(public_key.to_string(), status);
}

pub fn port() -> Option<u16> {
    STATE.lock().unwrap().port
}

pub fn listen_error() -> Option<String> {
    STATE.lock().unwrap().listen_error.clone()
}

fn port_path() -> std::path::PathBuf {
    crate::paths::home().join("peer-port.json")
}

pub fn save_port(port: Option<std::num::NonZeroU16>) -> Result<()> {
    write_secret(&port_path(), &port)
}

pub fn configured_port() -> Option<std::num::NonZeroU16> {
    let path = port_path();
    match std::fs::read_to_string(&path) {
        Ok(value) => match serde_json::from_str(&value) {
            Ok(port) => port,
            Err(err) => {
                eprintln!("codey: invalid device port setting: {err}");
                None
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            eprintln!("codey: cannot read device port setting: {err}");
            None
        }
    }
}

pub fn port_override() -> Option<u16> {
    std::env::var("CODEY_PEER_PORT").ok()?.parse().ok()
}

pub fn default_port() -> u16 {
    let dev = crate::paths::home()
        .file_name()
        .is_some_and(|name| name.to_string_lossy().ends_with("-dev"));
    DEFAULT_PORT + u16::from(dev)
}

// ---------------------------------------------------------------------------
// Network addresses
// ---------------------------------------------------------------------------

fn classify(ip: IpAddr) -> Option<NetKind> {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            if a == 100 && (64..128).contains(&b) {
                Some(NetKind::Tailscale)
            } else if a == 10 || (a == 172 && (16..32).contains(&b)) || (a == 192 && b == 168) {
                Some(NetKind::Lan)
            } else {
                None
            }
        }
        // The listener is IPv4; v6 tailnet addresses are covered by the
        // MagicDNS name.
        IpAddr::V6(_) => None,
    }
}

/// Where other devices can reach this one directly.
pub fn local_endpoints() -> Vec<Endpoint> {
    let Some(port) = port() else { return Vec::new() };
    let mut out = Vec::new();
    if let Some(name) = STATE.lock().unwrap().tailscale_name.clone() {
        out.push(Endpoint { host: name, port, kind: NetKind::Tailscale });
    }
    for (_, ip) in local_ip_address::list_afinet_netifas().unwrap_or_default() {
        if let Some(kind) = classify(ip) {
            let host = ip.to_string();
            if !out.iter().any(|e: &Endpoint| e.host == host) {
                out.push(Endpoint { host, port, kind });
            }
        }
    }
    out
}

fn lookup_tailscale_name() -> Option<String> {
    for bin in [
        "tailscale",
        "/usr/local/bin/tailscale",
        "/opt/homebrew/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ] {
        let Ok(out) = crate::command(bin)
            .args(["status", "--json", "--self", "--peers=false"])
            .stderr(std::process::Stdio::null())
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let json: Value = serde_json::from_slice(&out.stdout).ok()?;
        let name = json["Self"]["DNSName"].as_str()?.trim_end_matches('.').to_string();
        return (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))).then_some(name);
    }
    None
}

mod crypto;
mod dial;
mod host;
#[cfg(test)]
mod tests;

pub use crypto::{
    INVITE_TTL, fingerprint, invite, invite_expires_in, is_peer_id, new_invite, pairing_code,
    parse_public_key, peer_id, public_key, reset_tickets,
};
pub use dial::{
    Offer, Via, accept, account_direct_due, check, connect, connect_account, decline,
    measure_account, pair_with_code, pair_with_device, remeasure, remove,
};
pub use host::start;

use crypto::{
    Invite, TRANSPORT_DRAIN_TIMEOUT, TRANSPORT_WRITE_TIMEOUT, WS_IDLE_TIMEOUT,
    WS_PING_INTERVAL, configure_tcp, exchange, initiate, initiate_account, issue_ticket, key_text,
    pair_secret, pairing_psk, parse_invite, prologue, random_key, read_frame, read_line,
    redeem_ticket, reply, spawn_transport, write_frame,
};
use host::refresh_peer;
