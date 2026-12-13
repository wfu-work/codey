//! Coding agents through agl's daemon protocol.
//!
//! Codey runs an agl daemon inside its own process, on a tokio runtime, and
//! talks to it over the daemon's local WebSocket API: the same protocol it
//! speaks to the daemon of another of the user's machines through a nex
//! stream (see [`crate::remote`]). One [`Backend`] is one such connection,
//! kept up across drops; [`backend`] hands out the one for a machine, `None`
//! being this one.
//!
//! GPUI runs its own executor, so every call here returns a future that runs
//! on the tokio runtime and can be awaited from any executor.

use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use agl::protocol::{AgentEvent, AgentInfo, EventEnvelope, WireMsg};
pub use agl::session::SessionMeta;
use anyhow::{Context as _, Result, anyhow, bail};
use futures::{
    SinkExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

/// How long a call waits for a dropped connection to come back.
const CONNECT_WAIT: Duration = Duration::from_secs(20);
/// A server reached over SSH may be installing its agent service first.
const SSH_CONNECT_WAIT: Duration = Duration::from_secs(240);
/// Listing agents probes every CLI; listing models may start one.
const CALL_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_BACKOFF: Duration = Duration::from_secs(15);

/// One model an agent can run, as agl lists it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default)]
    pub default: bool,
}

pub struct SessionOptions {
    pub agent: String,
    pub cwd: Option<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub access: String,
    pub resume: Option<String>,
    /// Appended to the agent's launch arguments (Settings → Agents); only
    /// for this machine's agl, which alone accepts them.
    pub extra_args: Vec<String>,
    /// Keep no native conversation on disk (only sent when the agent supports
    /// agl's `ephemeral` feature, e.g. connection tests).
    pub ephemeral: bool,
}


mod agents;
mod isolation;
mod daemon;
mod backend;
#[cfg(test)]
mod tests;

pub use agents::*;
pub use isolation::*;
pub use daemon::*;
pub use backend::*;

pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("codey-agents")
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

/// Run `fut` on the tokio runtime; await the result from any executor.
pub fn spawn<T: Send + 'static>(
    fut: impl Future<Output = Result<T>> + Send + 'static,
) -> impl Future<Output = Result<T>> + Send + 'static {
    let (tx, rx) = oneshot::channel();
    runtime().spawn(async move {
        let _ = tx.send(fut.await);
    });
    async move { rx.await.map_err(|_| anyhow!("the agent runtime stopped"))? }
}

