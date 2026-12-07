//! Device discovery, host routing and attachment transfer.

use super::*;

/// Ask `machine` to act on one of its threads, without waiting.
pub fn ask_owner(machine: String, method: &'static str, params: serde_json::Value) {
    agl_bridge::runtime().spawn(async move {
        if let Err(err) = live::ask(machine, method, params).await {
            eprintln!("codey: {method} on another device failed: {err}");
        }
    });
}



/// Resolve attachments so every path in `paths` lives on `target_machine`
/// (`None` = this machine). Files already on `target_machine` pass straight
/// through; files from this machine or another remote device are copied over.
pub async fn resolve_attachments_for_target(
    target_machine: Option<&str>,
    paths: &[std::path::PathBuf],
    sources: &std::collections::HashMap<std::path::PathBuf, String>,
) -> Result<Vec<std::path::PathBuf>, String> {
    use base64::Engine as _;
    let mut resolved = Vec::with_capacity(paths.len());
    for path in paths {
        let src = sources.get(path).map(String::as_str);
        // Already on the target machine: keep its exact path without copying.
        if src == target_machine {
            resolved.push(path.clone());
            continue;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();

        // Read bytes from source (local disk or another remote device).
        let (bytes, local_copy): (Vec<u8>, Option<std::path::PathBuf>) = match src {
            None => {
                let too_big = std::fs::metadata(path).map(|m| m.len() > MAX_UPLOAD).unwrap_or(false);
                if too_big {
                    return Err(tf("{name} is too large to send to another device (25 MB at most)", &[("name", name)]));
                }
                let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
                (bytes, Some(path.clone()))
            }
            Some(src_machine) => {
                let file = agl_bridge::backend(Some(src_machine))
                    .call("fs.read", serde_json::json!({ "path": path }))
                    .await
                    .map_err(|err| format!("{}: {err:#}", t("Could not read file")))?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(file["content_base64"].as_str().unwrap_or_default())
                    .map_err(|err| err.to_string())?;
                if bytes.len() as u64 > MAX_UPLOAD {
                    return Err(tf("{name} is too large to send to another device (25 MB at most)", &[("name", name)]));
                }
                (bytes, None)
            }
        };

        // Deliver bytes to target_machine (`None` = save locally in images dir).
        let Some(machine) = target_machine else {
            let dir = crate::paths::images();
            let _ = std::fs::create_dir_all(&dir);
            let safe_name = if name.is_empty() { "attachment".to_string() } else { name };
            let dest = dir.join(format!("{}-{safe_name}", uuid::Uuid::new_v4().simple()));
            std::fs::write(&dest, &bytes).map_err(|err| format!("{}: {err}", dest.display()))?;
            resolved.push(dest);
            continue;
        };

        // A server with no Codey to take the file: it goes over SSH.
        if crate::ssh::is_ssh(machine) && !crate::ssh::keeps_own(machine) {
            let (upload_path, cleanup) = match local_copy {
                Some(p) => (p, None),
                None => {
                    let temp = std::env::temp_dir().join(format!(
                        "codey-xfer-{}-{}",
                        uuid::Uuid::new_v4().simple(),
                        if name.is_empty() { "file" } else { &name }
                    ));
                    std::fs::write(&temp, &bytes).map_err(|err| err.to_string())?;
                    (temp.clone(), Some(temp))
                }
            };
            let remote = crate::ssh::upload(machine, &upload_path)
                .await
                .map_err(|err| format!("{}: {err:#}", t("Could not send the attachment to the other device")));
            if let Some(temp) = cleanup {
                let _ = std::fs::remove_file(temp);
            }
            resolved.push(remote?);
            continue;
        }
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        let reply = agl_bridge::backend_for(Some(machine), crate::sync::SERVICE)
            .call("files.put", serde_json::json!({ "name": name, "data": data }))
            .await
            .map_err(|err| format!("{}: {err:#}", t("Could not send the attachment to the other device")))?;
        let remote = reply["path"].as_str().ok_or_else(|| t("Could not send the attachment to the other device").to_string())?;
        resolved.push(std::path::PathBuf::from(remote));
    }
    Ok(resolved)
}



/// Every machine agents can run on besides this one: the user's devices
/// (as last listed, when the relay does not answer) and the servers reached
/// over SSH.
pub async fn other_machines() -> Vec<remote::Device> {
    let mut machines = remote::devices().await.unwrap_or_else(|_| remote::cached_devices());
    machines.extend(crate::ssh::devices());
    machines
}



impl Engine {
    // ---- Machines -----------------------------------------------------------

    pub fn set_hosts(&mut self, hosts: Vec<remote::Device>, cx: &mut Cx<Self>) {
        let hosts: Vec<_> = hosts.into_iter().filter(|d| !d.is_self && d.shares).collect();
        let ids = |list: &[remote::Device]| list.iter().map(|h| (h.id.clone(), h.name.clone(), h.usable())).collect::<Vec<_>>();
        if ids(&hosts) == ids(self.s().hosts()) {
            return;
        }
        // A machine that came back may list its agents now.
        let retry: Vec<String> = {
            let s = self.s();
            hosts
                .iter()
                .filter(|h| h.usable() && matches!(s.agents_cache().get(&Some(h.id.clone())), Some(Err(_))))
                .map(|h| h.id.clone())
                .collect()
        };
        *self.sm().hosts_mut() = hosts;
        for machine in retry {
            self.sm().agents_cache_mut().remove(&Some(machine.clone()));
            self.detect_agents(Some(machine), cx);
        }
        cx.notify();
    }

    /// What is left on a direct link to a device no longer paired: the
    /// threads that came through it were taken over by the device's current
    /// route (see `Incoming::Mirror`), except empty ones, which a device
    /// never lists; those go, and then the workspaces made to show them.
    /// Only unpaired links: a paired one may be the only way in while the
    /// relay is down, and an account device may just be away.
    pub fn sweep_unpaired_routes(&mut self, cx: &mut Cx<Self>) {
        let paired: HashSet<String> = crate::peer::peers().iter().map(|p| p.id()).collect();
        let gone = |machine: &str| {
            machine.starts_with("peer:") && !paired.contains(machine) && !agl_bridge::is_connected(machine)
        };
        let empty: Vec<u64> = {
            let s = self.s();
            s.store
                .threads
                .iter()
                .filter(|t| t.items.is_empty() && t.machine.as_deref().is_some_and(gone) && !s.is_busy(t.id))
                .map(|t| t.id)
                .collect()
        };
        for id in empty {
            self.remove_thread(id, false, cx);
        }
        let mut s = self.sm();
        let before = s.store.workspaces.len();
        let threads: HashSet<String> = s.store.threads.iter().filter_map(|t| t.machine.clone()).collect();
        s.store
            .workspaces
            .retain(|w| w.device.as_deref().is_none_or(|machine| !gone(machine) || threads.contains(machine)));
        if s.store.workspaces.len() != before {
            s.store.ensure_workspaces(&remote::this_name());
            s.store.save();
            drop(s);
            self.announce(HubEvent::WorkspacesChanged, cx);
            cx.notify();
        }
    }

    /// Look the account's machines up now, e.g. right after signing in.
    pub fn refresh_hosts(&mut self, cx: &mut Cx<Self>) {
        cx.spawn(async move |this, cx| {
            let hosts = other_machines().await;
            this.update(cx, |this, cx| this.set_hosts(hosts, cx)).ok();
        })
        .detach();
    }

    /// Detect `machine`'s agents (again); `AgentsDetected` tells when done.
    pub fn detect_agents(&mut self, machine: Option<String>, cx: &mut Cx<Self>) {
        if !self.sm().detecting_mut().insert(machine.clone()) {
            return;
        }
        let detect = agl_bridge::backend(machine.as_deref()).detect();
        cx.spawn(async move |this, cx| {
            let agents = detect.await.map_err(|err| format!("{err:#}"));
            this.update(cx, |this, cx| {
                {
                    let mut s = this.sm();
                    s.detecting_mut().remove(&machine);
                    s.agents_cache_mut().insert(machine.clone(), agents);
                }
                if machine.is_none() {
                    this.configure_pending_bots(cx);
                }
                cx.emit(HubEvent::AgentsDetected(machine));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

}
