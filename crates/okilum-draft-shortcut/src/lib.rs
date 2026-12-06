#[cfg(any(target_os = "macos", test))]
mod control;
#[cfg(any(target_os = "macos", test))]
mod preference;
#[cfg(any(target_os = "macos", test))]
mod service;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
