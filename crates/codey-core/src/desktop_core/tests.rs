use super::*;
use super::attach::*;
use crate::threads::ChatItem;

#[test]
fn desktop_only_attaches_to_its_matching_build_and_protocol() {
    let mut hello = json!({"version":"0.1.21", "protocol":PROTOCOL, "build":"new", "executable":"/old/codey"});
    assert!(use_running_build(&hello, "0.1.21", "new").unwrap());
    for previous in [json!("old"), Value::Null] {
        hello["build"] = previous;
        let error = use_running_build(&hello, "0.1.21", "new").unwrap_err().to_string();
        assert!(error.contains("/old/codey") && error.contains("tasks finish"));
    }
    hello["build"] = json!("new");
    hello["protocol"] = json!(0);
    assert!(use_running_build(&hello, "0.1.21", "new").is_err());
}

#[test]
fn only_an_older_package_can_be_restarted_for_an_upgrade() {
    let hello = json!({"version":"1.0.0-beta.2", "protocol":PROTOCOL});
    assert!(!use_running_build(&hello, "1.0.0", "new").unwrap());
    assert!(use_running_build(&hello, "1.0.0-beta.1", "old").unwrap());
    assert!(use_running_build(&json!({"version":"0.9.0", "protocol":PROTOCOL+1}), "1.0.0", "new").is_err());
}

#[test]
fn attach_retries_managed_service_and_falls_back_when_lock_stays_free() {
    let t0 = std::time::Instant::now();
    assert_eq!(next_start_action(ServiceStart::Idle, false, t0), StartAction::Wait);
    assert_eq!(next_start_action(ServiceStart::Idle, true, t0), StartAction::StartManaged);

    let managed = ServiceStart::Managed { started_at: t0, retried: false };
    assert_eq!(next_start_action(managed, true, t0 + Duration::from_millis(500)), StartAction::Wait);
    // Once the service holds engine.lock, never retry or double-spawn.
    assert_eq!(next_start_action(managed, false, t0 + SERVICE_RETRY_DELAY), StartAction::Wait);
    // If engine.lock is still free past the retry delay, retry the managed service.
    assert_eq!(next_start_action(managed, true, t0 + SERVICE_RETRY_DELAY), StartAction::RetryManaged);

    let retried = ServiceStart::Managed { started_at: t0 + SERVICE_RETRY_DELAY, retried: true };
    assert_eq!(
        next_start_action(retried, true, t0 + SERVICE_RETRY_DELAY + Duration::from_millis(500)),
        StartAction::Wait
    );
    assert_eq!(
        next_start_action(retried, false, t0 + SERVICE_RETRY_DELAY + SERVICE_FALLBACK_DELAY),
        StartAction::Wait
    );
    assert_eq!(
        next_start_action(retried, true, t0 + SERVICE_RETRY_DELAY + SERVICE_FALLBACK_DELAY),
        StartAction::FallbackDirect
    );
    assert_eq!(
        next_start_action(ServiceStart::Direct { started_at: t0 }, true, t0 + Duration::from_secs(60)),
        StartAction::Wait
    );
}

#[test]
fn hung_service_recovery_handles_older_same_and_newer_versions() {
    let t0 = std::time::Instant::now();
    let mut recovered = HashSet::new();

    // Older version holding the lock without answering hello recovers after STALE_UPGRADE_GRACE.
    assert_eq!(
        hung_service_action(
            ServiceStart::Idle,
            STALE_UPGRADE_GRACE - Duration::from_millis(100),
            Some((77062, Some("0.1.26"))),
            "0.1.28",
            &recovered,
        ),
        HungAction::Wait
    );
    assert_eq!(
        hung_service_action(
            ServiceStart::Idle,
            STALE_UPGRADE_GRACE,
            Some((77062, Some("0.1.26"))),
            "0.1.28",
            &recovered,
        ),
        HungAction::Recover(77062)
    );

    // Once recovered, never attempt to kill the same PID twice.
    recovered.insert(77062);
    assert_eq!(
        hung_service_action(
            ServiceStart::Idle,
            Duration::from_secs(60),
            Some((77062, Some("0.1.26"))),
            "0.1.28",
            &recovered,
        ),
        HungAction::Wait
    );

    // Same version gets HUNG_SERVICE_GRACE when Idle, FRESH_START_GRACE when freshly started.
    assert_eq!(
        hung_service_action(
            ServiceStart::Idle,
            STALE_UPGRADE_GRACE,
            Some((88001, Some("0.1.28"))),
            "0.1.28",
            &recovered,
        ),
        HungAction::Wait
    );
    assert_eq!(
        hung_service_action(
            ServiceStart::Idle,
            HUNG_SERVICE_GRACE,
            Some((88001, Some("0.1.28"))),
            "0.1.28",
            &recovered,
        ),
        HungAction::Recover(88001)
    );
    assert_eq!(
        hung_service_action(
            ServiceStart::Managed { started_at: t0, retried: false },
            HUNG_SERVICE_GRACE,
            Some((88002, Some("0.1.28"))),
            "0.1.28",
            &recovered,
        ),
        HungAction::Wait
    );
    assert_eq!(
        hung_service_action(
            ServiceStart::Managed { started_at: t0, retried: false },
            FRESH_START_GRACE,
            Some((88002, Some("0.1.28"))),
            "0.1.28",
            &recovered,
        ),
        HungAction::Recover(88002)
    );

    // Newer version is NEVER killed.
    assert_eq!(
        hung_service_action(
            ServiceStart::Idle,
            HUNG_SERVICE_GRACE,
            Some((99001, Some("0.2.0"))),
            "0.1.28",
            &recovered,
        ),
        HungAction::NewerVersion("0.2.0".into())
    );
}

#[test]
fn transcript_delta_keeps_only_the_matching_prefix() {
    let mut thread = Thread::new(None, "codex".into(), "ask".into());
    thread.items = vec![
        ChatItem::User("question".into()),
        ChatItem::Assistant("first".into()),
    ];
    let mut history = DesktopHistory::default();
    let (initial, prefix) = history.thread(&thread, false);
    assert_eq!((prefix, initial.items.len()), (0, 2));
    // Equal-length text replacements and appended streaming text both count.
    thread.items[1] = ChatItem::Assistant("later".into());
    let (delta, prefix) = history.thread(&thread, true);
    assert_eq!(prefix, 1);
    assert!(matches!(&delta.items[..], [ChatItem::Assistant(s)] if s == "later"));
    let (again, prefix) = history.thread(&thread, false);
    assert_eq!((prefix, again.items.len()), (0, 2));
}

#[test]
fn desktop_preferences_leave_transcripts_and_tasks_with_the_owner() {
    let mut store = Store::default();
    let t = Thread::new(None, "codex".into(), "ask".into());
    store.threads.push(t);
    set_preferences(
        &mut store,
        &json!({"theme":"daylight","sidebar_tabs":{"projects":false,"chats":false,"bots":false,"terminal":false},"sidebar_layout":"left","threads":[],"tasks":[]}),
    )
    .unwrap();
    assert_eq!(store.theme.as_deref(), Some("daylight"));
    assert!(store.sidebar_tabs.projects && !store.sidebar_tabs.chats && !store.sidebar_tabs.bots && !store.sidebar_tabs.terminal);
    assert_eq!(store.sidebar_layout, crate::threads::SidebarLayout::Left);
    assert_eq!(store.threads.len(), 1);
    let fields = preferences(&store);
    assert!(fields.get("threads").is_none());
    assert!(fields.get("tasks").is_none());
    assert!(fields.get("bots").is_none());
    assert!(fields.get("groups").is_none());
}

#[test]
fn chat_metadata_survives_an_unchanged_transcript_delta() {
    let mut thread = Thread::new(None, String::new(), "ask".into());
    thread.group = Some(bots::Chat::default());
    let mut history = DesktopHistory::default();
    history.thread(&thread, false);
    thread
        .group
        .as_mut()
        .unwrap()
        .messages
        .push(bots::GroupMessage::user("hello".into(), Vec::new()));
    let (record, _) = history.thread(&thread, true);
    assert!(record.items.is_empty());
    assert_eq!(record.group.unwrap().messages[0].text, "hello");
}

#[test]
fn classify_running_build_distinguishes_compatible_and_incompatible_upgrades() {
    let same_proto = json!({"version":"0.1.33", "protocol":PROTOCOL, "build":"old"});
    assert_eq!(
        classify_running_build(&same_proto, "0.1.34", "new").unwrap(),
        BuildDecision::UpgradeCompatible
    );

    let old_proto = json!({"version":"0.1.33", "protocol":0, "build":"old"});
    assert_eq!(
        classify_running_build(&old_proto, "0.1.34", "new").unwrap(),
        BuildDecision::UpgradeIncompatible
    );

    let newer_compatible = json!({"version":"0.1.35", "protocol":PROTOCOL, "build":"newer"});
    assert_eq!(
        classify_running_build(&newer_compatible, "0.1.34", "cur").unwrap(),
        BuildDecision::Use
    );

    let exact = json!({"version":"0.1.34", "protocol":PROTOCOL, "build":"cur"});
    assert_eq!(
        classify_running_build(&exact, "0.1.34", "cur").unwrap(),
        BuildDecision::Use
    );
}

#[test]
fn snapshot_is_local_idle_ignores_remote_work_and_catches_local_work() {
    let mut store = Store::default();
    let local = Thread::new(None, "codex".into(), "ask".into());
    let local_id = local.id;
    let mut remote = Thread::new(None, "codex".into(), "ask".into());
    remote.machine = Some("mbp".into());
    let remote_id = remote.id;
    store.threads.push(local);
    store.threads.push(remote);

    let mut shared = Shared::new(store);
    let mut history = DesktopHistory::default();

    // Running remote thread does not block local idle.
    shared.running.insert(remote_id);
    let snap: Snapshot = serde_json::from_value(
        snapshot(&shared, &json!({}), &mut history).unwrap(),
    )
    .unwrap();
    assert!(snapshot_is_local_idle(&snap));

    // Running local thread marks service busy.
    shared.running.insert(local_id);
    let snap: Snapshot = serde_json::from_value(
        snapshot(&shared, &json!({}), &mut history).unwrap(),
    )
    .unwrap();
    assert!(!snapshot_is_local_idle(&snap));
    shared.running.remove(&local_id);

    // Local running scheduled task marks service busy, remote one does not.
    let mut remote_task = crate::tasks::ScheduledTask::new(
        "remote".into(),
        "ping".into(),
        crate::tasks::Schedule::every(300),
        crate::tasks::Target::NewThread,
        crate::tasks::RunContext::default(),
    );
    remote_task.device = Some("mbp".into());
    remote_task.last_status = crate::tasks::RunStatus::Running;
    shared.store.tasks.push(remote_task);
    let snap: Snapshot = serde_json::from_value(
        snapshot(&shared, &json!({}), &mut history).unwrap(),
    )
    .unwrap();
    assert!(snapshot_is_local_idle(&snap));

    let mut local_task = crate::tasks::ScheduledTask::new(
        "local".into(),
        "ping".into(),
        crate::tasks::Schedule::every(300),
        crate::tasks::Target::NewThread,
        crate::tasks::RunContext::default(),
    );
    local_task.last_status = crate::tasks::RunStatus::Running;
    shared.store.tasks.push(local_task);
    let snap: Snapshot = serde_json::from_value(
        snapshot(&shared, &json!({}), &mut history).unwrap(),
    )
    .unwrap();
    assert!(!snapshot_is_local_idle(&snap));
    shared.store.tasks.clear();

    // Local bot member turns and sequential group queues block deferred upgrades until finished.
    shared.member_turns.insert(local_id, ("turn-1".into(), 0));
    let snap: Snapshot = serde_json::from_value(
        snapshot(&shared, &json!({}), &mut history).unwrap(),
    )
    .unwrap();
    assert!(!shared.is_idle());
    assert!(!snapshot_is_local_idle(&snap));
    shared.member_turns.remove(&local_id);

    shared.client_group_queued.insert(local_id);
    assert!(!shared.is_idle());
    shared.client_group_queued.remove(&local_id);

    // Remote group queues never block local idle.
    shared.client_group_queued.insert(remote_id);
    assert!(shared.is_idle());
}

#[test]
fn core_state_tracks_events_and_eviction_floor_in_isolation() {
    let state = CoreState::new();
    assert_eq!(state.current_revision(), 1);

    state.record_change(Signal::Emit(HubEvent::ThreadChanged(10)));
    state.record_change(Signal::Notify);
    state.record_change(Signal::Emit(HubEvent::WorkspacesChanged));

    let (rev, reset, events) = state.events_since(Some(state.instance()), 1);
    assert_eq!(rev, 4);
    assert!(!reset);
    assert_eq!(events.len(), 2);

    // Mismatched instance forces a full reset.
    let (_, reset_other, _) = state.events_since(Some("other-instance"), 2);
    assert!(reset_other);

    // Overflowing the ring buffer advances `floor`, forcing a reset for stale cursors.
    for id in 0..(EVENT_RING_CAPACITY as u64 + 5) {
        state.record_change(Signal::Emit(HubEvent::ThreadChanged(id)));
    }
    let (rev_after, reset_stale, _) = state.events_since(Some(state.instance()), 1);
    assert!(rev_after > 515);
    assert!(reset_stale);
}

#[test]
fn attach_state_tracks_capabilities_and_pending_upgrade_in_isolation() {
    let attach = AttachState::new();
    assert!(!attach.supports_stream());
    assert!(!attach.supports_rpc_session());
    assert!(attach.pending_upgrade().is_none());

    attach.set_supports_stream(true);
    attach.set_supports_rpc_session(true);
    assert!(attach.supports_stream());
    assert!(attach.supports_rpc_session());

    attach.set_pending_upgrade(Some(PendingServiceUpgrade {
        running_version: "0.1.29".into(),
        target_version: "0.1.30".into(),
        pid: Some(4321),
        server_managed: true,
        switching: false,
    }));
    attach.set_pending_upgrade_switching(true);
    let pending = attach.pending_upgrade().unwrap();
    assert!(pending.switching);
    assert_eq!(pending.pid, Some(4321));

    attach.set_pending_upgrade(None);
    assert!(attach.pending_upgrade().is_none());
}
