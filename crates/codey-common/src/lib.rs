//! Shared leaf utilities, identifiers, paths, themes, and pure data structures.

pub use codey_i18n as i18n;

pub mod bot_avatars;
pub mod chat_tabs;
pub mod ids;
#[cfg(target_os = "macos")]
pub mod macos_volume;
pub mod paths;
pub mod power;
pub mod script_connect;
pub mod themes;

/// A command to run out of sight. Windows opens a console window for every
/// console program a GUI app starts, unless told not to: one flashes up and
/// takes the keyboard each time `git` or the like runs.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
