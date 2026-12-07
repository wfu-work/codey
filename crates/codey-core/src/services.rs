//! Centralized lifecycle coordination for `codey serve`.
//!
//! Keeps service teardown ordering deterministic in one place instead of
//! scattering resource cleanup across unrelated modules.

/// Stop advertising local endpoints and tear down every background subsystem
/// owned by `codey serve` in dependency order.
pub fn shutdown_service() {
    // 1. Stop accepting local CLI / desktop control and sync connections first
    //    so a launching desktop does not attach to a shutting-down daemon.
    crate::device_cli::stop_headless();
    crate::sync::remove_core_file();
    crate::hub::quitting();

    // 2. Terminate auxiliary host daemons (remote Chromium, persistent PTYs).
    crate::browser_host::shutdown();
    crate::pty_host::shutdown();

    // 3. Flush and join the background SQLite writer thread before stopping
    //    network relays and the embedded agent SDK.
    crate::db::shutdown_writer();
    crate::remote::stop_hosting();
    crate::agl_bridge::shutdown();
}
