// The private preference store uses Unix permissions and file locking.
#[cfg(any(target_os = "macos", all(test, unix)))]
mod control;
#[cfg(any(target_os = "macos", all(test, unix)))]
mod preference;
#[cfg(any(target_os = "macos", test))]
mod service;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
