//! Client-side edit diffing, action acknowledgement tracking, and reachability cache.

use super::*;
use std::cell::RefCell;
#[derive(Default)]
struct Baseline {
    prefs: Value,
    workspaces: HashMap<String, Value>,
    threads: HashMap<u64, Value>,
}
thread_local! {
    static BASE: RefCell<Baseline> = RefCell::default();
    static ACK: RefCell<(String,u64)> = RefCell::default();
    static REACH: RefCell<HashMap<String,Reach>> = RefCell::default();
    static BOTS_UNSUPPORTED: RefCell<HashSet<String>> = RefCell::default();
}
fn fields(old: &Value, new: &Value) -> serde_json::Map<String, Value> {
    new.as_object()
        .into_iter()
        .flatten()
        .filter(|(k, v)| old.get(k) != Some(*v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}
impl Baseline {
    fn of(s: &Store) -> Self {
        Self {
            prefs: preferences(s),
            workspaces: s
                .workspaces
                .iter()
                .map(|w| (w.id.clone(), json!(w)))
                .collect(),
            threads: s
                .threads
                .iter()
                .map(|t| (t.id, json!(Patch::of(t))))
                .collect(),
        }
    }
}
pub fn reset(s: &Store) {
    BASE.replace(Baseline::of(s));
}
pub fn save(s: &Store) -> Result<()> {
    anyhow::ensure!(
        BASE.with_borrow(|old| old.prefs.is_object()),
        "Waiting for the Codey service"
    );
    let next = Baseline::of(s);
    let edits = BASE.with_borrow(|old| {
        let mut changes = Edits {
            prefs: fields(&old.prefs, &next.prefs),
            ..Default::default()
        };
        for (id, w) in &next.workspaces {
            let mut delta = fields(old.workspaces.get(id).unwrap_or(&Value::Null), w);
            // Serde skips empty workspace maps and lists. Send their
            // empty values explicitly when the last entry was removed.
            if let Some(before) = old.workspaces.get(id).and_then(Value::as_object) {
                for (key, previous) in before {
                    if w.get(key).is_none() {
                        delta.insert(
                            key.clone(),
                            if previous.is_object() {
                                json!({})
                            } else {
                                json!([])
                            },
                        );
                    }
                }
            }
            if !delta.is_empty() {
                changes.workspaces.insert(id.clone(), Value::Object(delta));
            }
        }
        for t in &s.threads {
            let Some(before) = old.threads.get(&t.id) else {
                changes.new_threads.push(t.clone());
                continue;
            };
            let mut delta = fields(before, &next.threads[&t.id]);
            if !delta.is_empty() {
                if let Some(crate::threads::ChatItem::Handoff {
                    from_label,
                    to_label,
                    ..
                }) = t.items.last()
                {
                    delta.insert("from_label".into(), json!(from_label));
                    delta.insert("to_label".into(), json!(to_label));
                }
                changes.threads.insert(t.id, Value::Object(delta));
            }
        }
        changes
    });
    if !edits.empty() {
        action(Action::Save(Box::new(edits)))?;
        BASE.replace(next);
    }
    Ok(())
}
pub fn action(act: Action) -> Result<()> {
    action_result(act).map(drop)
}
pub fn record_ack(ack: &Value) -> Result<Value> {
    let instance = ack["instance"]
        .as_str()
        .context("missing core instance")?
        .to_string();
    let revision = ack["revision"].as_u64().context("missing core revision")?;
    ACK.with_borrow_mut(|(cur_instance, cur_rev)| {
        if *cur_instance != instance || revision > *cur_rev {
            *cur_instance = instance;
            *cur_rev = revision;
        }
    });
    Ok(ack.get("result").cloned().unwrap_or(Value::Null))
}
pub fn action_result(act: Action) -> Result<Value> {
    let ack = crate::device_cli::desktop_call("act", serde_json::to_value(act)?)?;
    record_ack(&ack)
}
pub fn current(s: &Snapshot) -> bool {
    ACK.with_borrow(|(instance, rev)| instance != &s.instance || *rev <= s.revision)
}
pub fn set_reach(map: HashMap<String, Reach>) {
    REACH.replace(map);
}
pub fn set_bots_unsupported(set: HashSet<String>) {
    BOTS_UNSUPPORTED.replace(set);
}
pub fn supports_bots(machine: &str) -> bool {
    BOTS_UNSUPPORTED.with_borrow(|set| !set.contains(machine))
}
pub fn reach(machine: &str) -> Reach {
    REACH.with_borrow(|m| m.get(machine).copied().unwrap_or(Reach::Unavailable))
}
