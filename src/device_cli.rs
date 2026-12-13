//! Desktop GPUI window listener & transfer approval prompts over `codey_core::device_cli`.

pub use codey_core::device_cli::*;

#[cfg(feature = "app")]
use futures::StreamExt as _;
#[cfg(feature = "app")]
use gpui_kit::*;
#[cfg(feature = "app")]
use crate::i18n::{t, tf};

#[cfg(feature = "app")]
pub type Listener = (
    futures::channel::mpsc::UnboundedReceiver<Ask>,
    futures::channel::mpsc::UnboundedReceiver<WindowAction>,
);

#[cfg(feature = "app")]
/// Attach the desktop window listener (`window.json`) to the GPUI app;
/// `open_window` shows a window when Codey is started again.
pub fn attach(
    cx: &mut App,
    listener: Option<Listener>,
    open_window: impl Fn(&mut App) + 'static,
) {
    let Some((mut asks, mut windows)) = listener else { return };
    cx.spawn(async move |cx| {
        while let Some(ask) = asks.next().await {
            cx.update(|cx| authorize(ask, cx));
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Some(action) = windows.next().await {
            cx.update(|cx| match action {
                WindowAction::Show => open_window(cx),
                WindowAction::Close => {
                    stop_desktop_listener();
                    crate::hub::quitting();
                    cx.quit();
                }
            });
        }
    })
    .detach();
}

/// Allow a move by the thread's access, asking when it says to.
#[cfg(feature = "app")]
fn authorize(ask: Ask, cx: &mut App) {
    if let Command::ApproveAutomation { kind, target, label, tool } = &ask.command {
        let is_browser = kind == "browser_site";
        let message = if is_browser {
            tf("Allow browser access to {target}?", &[("target", label.clone())])
        } else {
            tf("Allow Computer Use in {target}?", &[("target", label.clone())])
        };
        let detail = if is_browser {
            tf(
                "An agent wants to run `{tool}` on {target} in your Chrome browser.",
                &[("tool", tool.clone()), ("target", target.clone())],
            )
        } else {
            tf(
                "An agent wants to run `{tool}` in {target} on this Mac.",
                &[("tool", tool.clone()), ("target", label.clone())],
            )
        };
        let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) else {
            let _ = ask.reply.send(Err("no Codey window is open to ask the person".into()));
            return;
        };
        let buttons = vec![
            PromptButton::ok(t("Allow once")),
            PromptButton::new(t("Allow for session")),
            PromptButton::new(t("Always allow")),
            PromptButton::cancel(t("Deny")),
        ];
        cx.activate(true);
        let answer = window.update(cx, |_, window, cx| {
            window.prompt(PromptLevel::Info, &message, Some(&detail), &buttons, cx)
        });
        let Ok(answer) = answer else {
            let _ = ask.reply.send(Err("no Codey window is open to ask the person".into()));
            return;
        };
        cx.spawn(async move |_| {
            let result = match answer.await {
                Ok(0) => Ok("allow".to_string()),
                Ok(1) => Ok("allow_session".to_string()),
                Ok(2) => Ok("allow_always".to_string()),
                _ => Err("the person declined".to_string()),
            };
            let _ = ask.reply.send(result);
        })
        .detach();
        return;
    }
    let thread = ask.thread.and_then(|id| {
        let hub = crate::hub::hub(cx);
        let shared = hub.read(cx).shared();
        let s = shared.borrow();
        s.thread(id).map(|t| (id, t.title.clone()))
    });
    // The owner already checked access and requires a decision. A stale
    // GUI snapshot must never silently approve this request.
    let id = thread.as_ref().map(|(id, _)| *id);
    if id.is_some_and(is_always_allowed) {
        let _ = ask.reply.send(Ok("allow".into()));
        return;
    }
    let (message, detail) = match &ask.command {
        Command::Send { local, remote, .. } => (
            tf("Send “{file}” to {device}?", &[("file", file_name(local).unwrap_or_default()), ("device", ask.device.clone())]),
            tf("An agent asks to copy {local} to {remote} on {device}.", &[
                ("local", local.display().to_string()),
                ("remote", remote.clone()),
                ("device", ask.device.clone()),
            ]),
        ),
        Command::Fetch { local, remote, .. } => (
            tf("Fetch “{file}” from {device}?", &[
                ("file", remote.rsplit('/').next().unwrap_or(remote).to_string()),
                ("device", ask.device.clone()),
            ]),
            tf("An agent asks to copy {remote} on {device} to {local}.", &[
                ("local", local.display().to_string()),
                ("remote", remote.clone()),
                ("device", ask.device.clone()),
            ]),
        ),
        _ => unreachable!(),
    };
    let detail = match &thread {
        Some((_, title)) => format!("{detail}\n{}", tf("Thread: {title}", &[("title", crate::threads::display_title(title))])),
        None => detail,
    };
    let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) else {
        let _ = ask.reply.send(Err("no Codey window is open to ask the person".into()));
        return;
    };
    let mut buttons = vec![PromptButton::ok(t("Allow"))];
    if id.is_some() {
        buttons.push(PromptButton::new(t("Always allow in this thread")));
    }
    buttons.push(PromptButton::cancel(t("Deny")));
    let always_ix = if id.is_some() { Some(1) } else { None };
    let deny_ix = buttons.len() - 1;
    cx.activate(true);
    let answer = window.update(cx, |_, window, cx| window.prompt(PromptLevel::Info, &message, Some(&detail), &buttons, cx));
    let Ok(answer) = answer else {
        let _ = ask.reply.send(Err("no Codey window is open to ask the person".into()));
        return;
    };
    cx.spawn(async move |_| {
        let result = match answer.await {
            Ok(ix) if ix == deny_ix => Err("the person declined".to_string()),
            Ok(ix) => {
                if Some(ix) == always_ix
                    && let Some(id) = id
                {
                    mark_always_allowed(id);
                }
                Ok("allow".to_string())
            }
            Err(_) => Err("the person declined".to_string()),
        };
        let _ = ask.reply.send(result);
    })
    .detach();
}

