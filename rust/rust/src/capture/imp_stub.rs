//! Android / iOS / wasm 等无桌面抓屏能力的平台桩：保证 C ABI 可链接、安全返回空。

use super::{CaptureFrame, ScreenInfo, WindowInfo};

pub(crate) fn screens() -> Vec<ScreenInfo> { Vec::new() }
pub(crate) fn windows() -> Vec<WindowInfo> { Vec::new() }
pub(crate) fn capture_rect(_x: i32, _y: i32, _w: i32, _h: i32) -> Option<CaptureFrame> { None }
pub(crate) fn capture_window(_id: u64) -> Option<CaptureFrame> { None }
