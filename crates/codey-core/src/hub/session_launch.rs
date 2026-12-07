//! Pure construction of agent session options before async startup.

use super::*;

/// Build the immutable agent configuration before an async session starts.
/// Keeping this step free of `Cx` and backend calls makes session setup easy
/// to reason about without holding a `Shared` borrow across an await.
pub fn options(thread: &Thread, state: &Shared, id: u64, fresh: bool) -> SessionOptions {
    let from_agent = thread
        .bot
        .as_deref()
        .and_then(|bot_id| state.store.bot(bot_id).map(|bot| bot.name.clone()))
        .unwrap_or_else(|| thread.agent.clone());
    let extra_args = if thread.machine.is_none() {
        let mut args = agl_bridge::agent_protocol(&thread.agent)
            .and_then(|protocol| crate::agent_cli::session_extra_args(protocol, id, &thread.access, Some(&from_agent)))
            .unwrap_or_default();
        if let Some(user_args) = state.store.agent_args.get(&thread.agent) {
            args.extend(user_args.iter().cloned());
        }
        args
    } else {
        Vec::new()
    };
    SessionOptions {
        agent: thread.agent.clone(),
        cwd: thread.cwd(thread.member_of.and_then(|chat| state.thread(chat))),
        model: thread.model.clone(),
        effort: thread.effort.clone(),
        access: thread.access.clone(),
        resume: if fresh { None } else { thread.native_ids.get(&thread.agent).cloned() },
        extra_args,
        ephemeral: false,
    }
}
