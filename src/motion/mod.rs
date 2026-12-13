//! Global motion tokens, preferences, element extensions, and reusable animated components.
//!
//! Design principles (inspired by `mymail`'s tactile desktop motion system and built natively
//! on `gpui-base 0.8.1` springs/transitions):
//! - **Zero idle CPU**: every transition and spring is finite or auto-settling; settled springs
//!   schedule zero animation frames. Repeating spinners mount only while actively busy.
//! - **Respect `reduce_motion`**: every primitive immediately settles to its target when either
//!   the OS accessibility setting or Codey's in-app Motion preference disables animation.
//! - **Native WebView isolation**: surfaces hosting native OS WebViews (`BrowserSurface`,
//!   `GenerativeUiSurface`) must stay outside exit/opacity/offset wrappers.

pub mod components;
pub mod ext;
pub mod preference;
pub mod tokens;

#[allow(unused_imports)]
pub use components::{
    ActionState, AnimatedCloseButton, ExpandingPill, MorphActionButton, SlidingAxis, SlidingTrack,
    animated_reveal, damped_progress, rotating_chevron,
};
#[allow(unused_imports)]
pub use ext::{MotionExt, MotionIconExt};
pub use preference::{MotionPreference, current as preference, init, set as set_preference};
