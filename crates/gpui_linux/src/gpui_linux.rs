#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod fast;
#[cfg(feature = "wayland")]
pub use fast::native_window;
mod linux;

pub use linux::{current_platform, linux_platform};
