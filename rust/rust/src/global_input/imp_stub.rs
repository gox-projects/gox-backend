//! 无桌面全局输入权限的平台桩（Android / iOS / wasm）。

pub(crate) fn start() -> bool { false }
pub(crate) fn stop() {}
pub(crate) fn pump() {}

/// 限时键位监视：非 Windows 平台无此机制（空实现，热键/平台钩子照旧）。
pub(crate) fn watch_set(_keys: &[std::ffi::c_int]) {}

/// 限时鼠标监视：非 Windows 平台无此机制（空实现）。
pub(crate) fn mouse_watch(_on: bool) {}
