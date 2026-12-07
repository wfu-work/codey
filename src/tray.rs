//! System tray / macOS menu bar icon for quick access when Codey stays running
//! in the background without an open window.

use gpui_kit::{Action, App};

use crate::i18n::t;

const SETTING: &str = "show_tray_icon";

/// Embedded monochrome template PNG (72x72 px, alpha-cutout eyes & star) for
/// crisp Retina rendering at 18x18 pt in the macOS menu bar.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
const TRAY_ICON_PNG: &[u8] = include_bytes!("../assets/codey-tray.png");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayAction {
    Show,
    NewThread,
    OpenSettings,
    OpenUsage,
    Quit,
    QuitCompletely,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TrayMenuEntry {
    Header(String),
    Separator,
    Item { title: String, action: TrayAction },
}

/// Whether the system tray / menu bar icon is enabled by the user.
pub fn enabled() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    crate::db::Db::open(&crate::paths::database())
        .ok()
        .and_then(|db| db.setting::<bool>(SETTING))
        .unwrap_or(true)
}

pub fn set_enabled(on: bool, cx: &mut App) {
    if let Ok(db) = crate::db::Db::open(&crate::paths::database()) {
        db.set_setting(SETTING, &on);
    }
    refresh(cx);
}

/// Whether closing the last window should leave the GUI process alive so the
/// menu bar icon remains accessible.
pub fn keeps_app_alive() -> bool {
    should_keep_alive(cfg!(target_os = "macos"), enabled(), crate::background::enabled())
}

fn should_keep_alive(supported_platform: bool, tray_enabled: bool, background_enabled: bool) -> bool {
    supported_platform && tray_enabled && background_enabled
}

fn menu_entries(background_enabled: bool) -> Vec<TrayMenuEntry> {
    let mut entries = vec![
        TrayMenuEntry::Header(format!("Codey v{}", env!("CARGO_PKG_VERSION"))),
        TrayMenuEntry::Separator,
        TrayMenuEntry::Item { title: t("Show Codey").to_string(), action: TrayAction::Show },
        TrayMenuEntry::Item { title: t("New Thread").to_string(), action: TrayAction::NewThread },
        TrayMenuEntry::Item { title: t("Settings…").to_string(), action: TrayAction::OpenSettings },
        TrayMenuEntry::Item { title: t("Usage…").to_string(), action: TrayAction::OpenUsage },
        TrayMenuEntry::Separator,
        TrayMenuEntry::Item { title: t("Quit Codey").to_string(), action: TrayAction::Quit },
    ];
    if background_enabled {
        entries.push(TrayMenuEntry::Item {
            title: t("Quit Codey Completely").to_string(),
            action: TrayAction::QuitCompletely,
        });
    }
    entries
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn handle_action(action: TrayAction, cx: &mut App) {
    match action {
        TrayAction::Show => crate::background::show(cx),
        TrayAction::NewThread => dispatch_on_window(crate::NewThread, cx),
        TrayAction::OpenSettings => dispatch_on_window(crate::OpenSettings, cx),
        TrayAction::OpenUsage => dispatch_on_window(crate::OpenUsage, cx),
        TrayAction::Quit => {
            stop();
            crate::background::quit(cx);
        }
        TrayAction::QuitCompletely => {
            stop();
            crate::background::quit_completely(cx);
        }
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn dispatch_on_window<A: Action + Clone>(action: A, cx: &mut App) {
    crate::background::show(cx);
    let target = cx.active_window().or_else(|| cx.windows().first().copied());
    if let Some(window) = target {
        let _ = window.update(cx, |_, window, _| {
            let action = action.clone();
            window.on_next_frame(move |window, cx| {
                window.dispatch_action(Box::new(action), cx);
            });
            window.refresh();
        });
    }
}

pub fn start(cx: &mut App) {
    #[cfg(target_os = "macos")]
    macos::start(cx);
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
}

pub fn refresh(cx: &mut App) {
    #[cfg(target_os = "macos")]
    macos::refresh(cx);
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
}

pub fn stop() {
    #[cfg(target_os = "macos")]
    macos::stop();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use futures::{StreamExt as _, channel::mpsc};
    use gpui_kit::App;
    use objc2::{
        DefinedClass, Encode, Encoding, MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject, Bool, NSObject, Sel},
        sel,
    };
    use objc2_foundation::NSString;

    use super::{TRAY_ICON_PNG, TrayAction, TrayMenuEntry, enabled, handle_action, menu_entries};

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    /// NSSquareStatusItemLength (-2.0) gives a native square menu bar slot.
    const SQUARE_STATUS_ITEM_LENGTH: f64 = -2.0;
    const TRAY_ICON_PT: f64 = 18.0;

    /// Matches macOS 64-bit `NSSize` / `CGSize` ABI (`{CGSize=dd}`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NsSize {
        width: f64,
        height: f64,
    }

    // SAFETY: Layout matches `CGSize` / `NSSize` on 64-bit macOS.
    unsafe impl Encode for NsSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    struct DelegateState {
        sender: mpsc::UnboundedSender<TrayAction>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and TrayDelegate only runs on the main thread.
        #[unsafe(super = NSObject)]
        #[thread_kind = MainThreadOnly]
        #[ivars = DelegateState]
        struct TrayDelegate;

        impl TrayDelegate {
            #[unsafe(method(trayShow:))]
            fn on_show(&self, _sender: *const AnyObject) {
                let _ = self.ivars().sender.unbounded_send(TrayAction::Show);
            }

            #[unsafe(method(trayNewThread:))]
            fn on_new_thread(&self, _sender: *const AnyObject) {
                let _ = self.ivars().sender.unbounded_send(TrayAction::NewThread);
            }

            #[unsafe(method(trayOpenSettings:))]
            fn on_open_settings(&self, _sender: *const AnyObject) {
                let _ = self.ivars().sender.unbounded_send(TrayAction::OpenSettings);
            }

            #[unsafe(method(trayOpenUsage:))]
            fn on_open_usage(&self, _sender: *const AnyObject) {
                let _ = self.ivars().sender.unbounded_send(TrayAction::OpenUsage);
            }

            #[unsafe(method(trayQuit:))]
            fn on_quit(&self, _sender: *const AnyObject) {
                let _ = self.ivars().sender.unbounded_send(TrayAction::Quit);
            }

            #[unsafe(method(trayQuitCompletely:))]
            fn on_quit_completely(&self, _sender: *const AnyObject) {
                let _ = self.ivars().sender.unbounded_send(TrayAction::QuitCompletely);
            }
        }
    );

    impl TrayDelegate {
        fn new(main_thread: MainThreadMarker, sender: mpsc::UnboundedSender<TrayAction>) -> Retained<Self> {
            let delegate = Self::alloc(main_thread).set_ivars(DelegateState { sender });
            // SAFETY: Standard NSObject initialization.
            unsafe { msg_send![super(delegate), init] }
        }
    }

    struct MountedTray {
        status_item: Retained<AnyObject>,
        delegate: Retained<TrayDelegate>,
        _menu: Retained<AnyObject>,
    }

    struct TrayState {
        sender: mpsc::UnboundedSender<TrayAction>,
        mounted: Option<MountedTray>,
    }

    thread_local! {
        static TRAY: RefCell<Option<TrayState>> = const { RefCell::new(None) };
    }

    pub(super) fn start(cx: &mut App) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        let already_started = TRAY.with(|slot| slot.borrow().is_some());
        if already_started {
            refresh(cx);
            return;
        }
        let (sender, mut receiver) = mpsc::unbounded();
        TRAY.with(|slot| {
            *slot.borrow_mut() = Some(TrayState { sender, mounted: None });
        });
        cx.spawn(async move |cx| {
            while let Some(action) = receiver.next().await {
                cx.update(|cx| handle_action(action, cx));
            }
        })
        .detach();
        refresh(cx);
    }

    pub(super) fn refresh(_cx: &mut App) {
        let Some(main_thread) = MainThreadMarker::new() else {
            return;
        };
        let want = enabled();
        let bg_enabled = crate::background::enabled();
        TRAY.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if !want {
                if let Some(mounted) = state.mounted.take() {
                    remove_status_item(&mounted.status_item);
                }
                return;
            }
            if let Some(mounted) = state.mounted.as_mut() {
                if let Some(menu) = build_menu(&mounted.delegate, bg_enabled) {
                    // SAFETY: `status_item` is a valid NSStatusItem and `menu` is a valid NSMenu.
                    unsafe {
                        let _: () = msg_send![&*mounted.status_item, setMenu: &*menu];
                    }
                    mounted._menu = menu;
                }
                return;
            }
            state.mounted = mount_status_item(main_thread, state.sender.clone(), bg_enabled);
        });
    }

    pub(super) fn stop() {
        if MainThreadMarker::new().is_none() {
            return;
        }
        TRAY.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut()
                && let Some(mounted) = state.mounted.take()
            {
                remove_status_item(&mounted.status_item);
            }
        });
    }

    fn selector_for(action: TrayAction) -> Sel {
        match action {
            TrayAction::Show => sel!(trayShow:),
            TrayAction::NewThread => sel!(trayNewThread:),
            TrayAction::OpenSettings => sel!(trayOpenSettings:),
            TrayAction::OpenUsage => sel!(trayOpenUsage:),
            TrayAction::Quit => sel!(trayQuit:),
            TrayAction::QuitCompletely => sel!(trayQuitCompletely:),
        }
    }

    fn mount_status_item(
        main_thread: MainThreadMarker,
        sender: mpsc::UnboundedSender<TrayAction>,
        background_enabled: bool,
    ) -> Option<MountedTray> {
        let status_bar_cls = AnyClass::get(c"NSStatusBar")?;
        // SAFETY: Called on the main thread; systemStatusBar returns the shared NSStatusBar.
        let status_bar: Retained<AnyObject> = unsafe { msg_send![status_bar_cls, systemStatusBar] };
        let status_item: Retained<AnyObject> =
            unsafe { msg_send![&*status_bar, statusItemWithLength: SQUARE_STATUS_ITEM_LENGTH] };

        let button: Option<Retained<AnyObject>> = unsafe { msg_send![&*status_item, button] };
        if let Some(button) = button {
            if let Some(image) = load_template_icon() {
                unsafe {
                    let _: () = msg_send![&*button, setImage: &*image];
                }
            }
            let tooltip = NSString::from_str("Codey");
            unsafe {
                let _: () = msg_send![&*button, setToolTip: &*tooltip];
            }
        }

        let delegate = TrayDelegate::new(main_thread, sender);
        let menu = build_menu(&delegate, background_enabled)?;
        unsafe {
            let _: () = msg_send![&*status_item, setMenu: &*menu];
        }
        Some(MountedTray { status_item, delegate, _menu: menu })
    }

    fn remove_status_item(status_item: &AnyObject) {
        let Some(status_bar_cls) = AnyClass::get(c"NSStatusBar") else {
            return;
        };
        // SAFETY: Removing a previously created NSStatusItem on the main thread.
        unsafe {
            let status_bar: Retained<AnyObject> = msg_send![status_bar_cls, systemStatusBar];
            let _: () = msg_send![&*status_bar, removeStatusItem: status_item];
        }
    }

    fn load_template_icon() -> Option<Retained<AnyObject>> {
        let data_cls = AnyClass::get(c"NSData")?;
        let image_cls = AnyClass::get(c"NSImage")?;
        // SAFETY: `TRAY_ICON_PNG` is a valid static byte slice.
        unsafe {
            let data: Retained<AnyObject> = msg_send![
                data_cls,
                dataWithBytes: TRAY_ICON_PNG.as_ptr() as *const c_void,
                length: TRAY_ICON_PNG.len()
            ];
            let image: Option<Retained<AnyObject>> =
                msg_send![msg_send![image_cls, alloc], initWithData: &*data];
            let image = image?;
            let _: () = msg_send![&*image, setSize: NsSize { width: TRAY_ICON_PT, height: TRAY_ICON_PT }];
            let _: () = msg_send![&*image, setTemplate: Bool::YES];
            Some(image)
        }
    }

    fn build_menu(delegate: &TrayDelegate, background_enabled: bool) -> Option<Retained<AnyObject>> {
        let menu_cls = AnyClass::get(c"NSMenu")?;
        let item_cls = AnyClass::get(c"NSMenuItem")?;
        let title = NSString::from_str("Codey");
        let empty = NSString::from_str("");

        // SAFETY: Constructing standard NSMenu / NSMenuItem objects on the main thread.
        unsafe {
            let menu: Retained<AnyObject> =
                msg_send![msg_send![menu_cls, alloc], initWithTitle: &*title];
            let _: () = msg_send![&*menu, setAutoenablesItems: Bool::NO];

            for entry in menu_entries(background_enabled) {
                let item: Retained<AnyObject> = match entry {
                    TrayMenuEntry::Separator => msg_send![item_cls, separatorItem],
                    TrayMenuEntry::Header(text) => {
                        let ns_text = NSString::from_str(&text);
                        let item: Retained<AnyObject> = msg_send![
                            msg_send![item_cls, alloc],
                            initWithTitle: &*ns_text,
                            action: None::<Sel>,
                            keyEquivalent: &*empty
                        ];
                        let _: () = msg_send![&*item, setEnabled: Bool::NO];
                        item
                    }
                    TrayMenuEntry::Item { title, action } => {
                        let ns_text = NSString::from_str(&title);
                        let item: Retained<AnyObject> = msg_send![
                            msg_send![item_cls, alloc],
                            initWithTitle: &*ns_text,
                            action: Some(selector_for(action)),
                            keyEquivalent: &*empty
                        ];
                        let _: () = msg_send![&*item, setTarget: delegate];
                        item
                    }
                };
                let _: () = msg_send![&*menu, addItem: &*item];
            }
            Some(menu)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TRAY_ICON_PNG, TrayAction, TrayMenuEntry, menu_entries, should_keep_alive};

    #[test]
    fn tray_menu_includes_quit_completely_only_when_background_enabled() {
        let with_bg = menu_entries(true);
        let actions_bg: Vec<TrayAction> = with_bg
            .iter()
            .filter_map(|e| match e {
                TrayMenuEntry::Item { action, .. } => Some(*action),
                _ => None,
            })
            .collect();
        assert_eq!(
            actions_bg,
            vec![
                TrayAction::Show,
                TrayAction::NewThread,
                TrayAction::OpenSettings,
                TrayAction::OpenUsage,
                TrayAction::Quit,
                TrayAction::QuitCompletely,
            ]
        );

        let without_bg = menu_entries(false);
        let actions_no_bg: Vec<TrayAction> = without_bg
            .iter()
            .filter_map(|e| match e {
                TrayMenuEntry::Item { action, .. } => Some(*action),
                _ => None,
            })
            .collect();
        assert_eq!(
            actions_no_bg,
            vec![
                TrayAction::Show,
                TrayAction::NewThread,
                TrayAction::OpenSettings,
                TrayAction::OpenUsage,
                TrayAction::Quit,
            ]
        );
    }

    #[test]
    fn tray_keeps_app_alive_only_when_supported_and_both_settings_enabled() {
        assert!(should_keep_alive(true, true, true));
        assert!(!should_keep_alive(true, false, true));
        assert!(!should_keep_alive(true, true, false));
        assert!(!should_keep_alive(false, true, true));
    }

    #[test]
    fn embedded_tray_icon_has_alpha_cutouts_for_template_rendering() {
        let img = image::load_from_memory(TRAY_ICON_PNG)
            .expect("embedded codey-tray.png decodes")
            .to_rgba8();
        assert_eq!(img.dimensions(), (72, 72));
        // Transparent outer corner.
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        // Solid silhouette center.
        assert_eq!(img.get_pixel(36, 36).0[3], 255);
        // Transparent cutouts for forehead star and both pill eyes.
        assert_eq!(img.get_pixel(36, 21).0[3], 0);
        assert_eq!(img.get_pixel(24, 41).0[3], 0);
        assert_eq!(img.get_pixel(48, 41).0[3], 0);
    }
}
