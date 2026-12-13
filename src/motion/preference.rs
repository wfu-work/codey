//! Persisted global motion preference wired into GPUI's `App::set_reduce_motion`.

use gpui_kit::{
    App, Global,
    base::apply_system_reduce_motion,
    component::Theme,
};

use super::tokens;

const SETTING: &str = "motion_preference";

/// User-selectable motion policy in Settings → Appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MotionPreference {
    /// Follow the operating system's Reduce Motion accessibility setting.
    #[default]
    System,
    /// Always play full animations regardless of OS setting.
    Enabled,
    /// Disable/minimize animations across Codey and `gpui-component`.
    Reduced,
}

impl MotionPreference {
    pub const ALL: [Self; 3] = [Self::System, Self::Enabled, Self::Reduced];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Enabled => "enabled",
            Self::Reduced => "reduced",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "enabled" => Self::Enabled,
            "reduced" => Self::Reduced,
            _ => Self::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Enabled => "On",
            Self::Reduced => "Reduced",
        }
    }
}

#[derive(Clone, Copy)]
struct MotionState {
    preference: MotionPreference,
    /// Snapshot of OS reduce-motion captured right after `gpui_kit::init(cx)`.
    system_reduce_motion: bool,
}

impl Global for MotionState {}

/// Initialize Codey's motion system right after `gpui_kit::init(cx)`.
pub fn init(cx: &mut App) {
    let system_reduce_motion = cx.reduce_motion();
    let preference = crate::db::Db::open(&crate::paths::database())
        .ok()
        .and_then(|db| db.setting::<String>(SETTING))
        .map(|s| MotionPreference::from_str(&s))
        .unwrap_or_default();

    cx.set_global(MotionState {
        preference,
        system_reduce_motion,
    });
    apply_preference(preference, system_reduce_motion, cx);
    sync_theme_tokens(cx);
}

/// Current motion preference.
pub fn current(cx: &App) -> MotionPreference {
    cx.try_global::<MotionState>()
        .map(|state| state.preference)
        .unwrap_or_default()
}

/// Update and persist the motion preference, taking effect immediately across all windows.
pub fn set(preference: MotionPreference, cx: &mut App) {
    if let Ok(db) = crate::db::Db::open(&crate::paths::database()) {
        db.set_setting(SETTING, &preference.as_str());
    }
    let system_reduce_motion = cx
        .try_global::<MotionState>()
        .map(|state| state.system_reduce_motion)
        .unwrap_or(false);
    cx.set_global(MotionState {
        preference,
        system_reduce_motion,
    });
    apply_preference(preference, system_reduce_motion, cx);
    cx.refresh_windows();
}

fn resolve_reduce_motion(preference: MotionPreference, system_reduce_motion: bool) -> bool {
    match preference {
        MotionPreference::System => system_reduce_motion,
        MotionPreference::Enabled => false,
        MotionPreference::Reduced => true,
    }
}

fn apply_preference(preference: MotionPreference, system_reduce_motion: bool, cx: &mut App) {
    let reduced = resolve_reduce_motion(preference, system_reduce_motion);
    cx.set_reduce_motion(reduced);
    if preference == MotionPreference::System {
        apply_system_reduce_motion(cx);
    }
}

/// Harmonize `gpui-component`'s shared `Theme::motion` tokens with Codey's tactile feel.
fn sync_theme_tokens(cx: &mut App) {
    let theme = Theme::global_mut(cx);
    theme.motion.spring_move = tokens::SPRING_SNAPPY;
    theme.motion.spring_control = tokens::SPRING_CONTROL;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_round_trips_strings() {
        for pref in MotionPreference::ALL {
            assert_eq!(MotionPreference::from_str(pref.as_str()), pref);
        }
        assert_eq!(MotionPreference::from_str("unknown"), MotionPreference::System);
    }

    #[test]
    fn resolve_reduce_motion_honors_user_and_system_modes() {
        assert!(resolve_reduce_motion(MotionPreference::Reduced, false));
        assert!(resolve_reduce_motion(MotionPreference::Reduced, true));
        assert!(!resolve_reduce_motion(MotionPreference::Enabled, true));
        assert!(!resolve_reduce_motion(MotionPreference::Enabled, false));
        assert!(resolve_reduce_motion(MotionPreference::System, true));
        assert!(!resolve_reduce_motion(MotionPreference::System, false));
    }
}
