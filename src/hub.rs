//! Desktop GPUI `Hub` view re-export layered on `codey_core::hub`.

pub use codey_core::hub::*;
#[cfg(feature = "app")]
pub use crate::hub_view::{Hub, hub};
