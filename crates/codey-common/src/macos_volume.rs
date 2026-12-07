//! Pure macOS read-only volume and App Translocation path checks.

use std::{ffi::CString, os::unix::ffi::OsStrExt as _, path::Path};

/// Whether `path` sits on a read-only volume (such as a mounted `.dmg`) or
/// inside a Gatekeeper App Translocation mount.
pub fn is_read_only_or_translocated(path: &Path) -> bool {
    is_translocated_path(path) || is_read_only_volume(path)
}

pub fn is_translocated_path(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == "AppTranslocation")
}

fn is_read_only_volume(path: &Path) -> bool {
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `cpath` is a valid NUL-terminated path and `stat` is writable.
    if unsafe { libc::statfs(cpath.as_ptr(), &mut stat) } != 0 {
        return false;
    }
    (stat.f_flags & libc::MNT_RDONLY as u32) != 0
}
