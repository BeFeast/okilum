//! Confirmation for a risk-bearing action; the dialog implementation lives in
//! `okilum_shell_platform::reader_confirm` (epic #3241).
pub(super) use okilum_shell_platform::reader_confirm::{choose, confirm, Body};

#[cfg(test)]
use super::*;
#[cfg(test)]
use gpui_component::WindowExt;
