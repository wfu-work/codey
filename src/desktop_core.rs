//! Desktop GPUI global wrapper over `codey_core::desktop_core`.

pub use codey_core::desktop_core::*;

#[cfg(feature = "app")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceUpgradeStatus(pub Option<PendingServiceUpgrade>);

#[cfg(feature = "app")]
impl gpui_kit::Global for ServiceUpgradeStatus {}
