//! Theme picker entry points; the widget lives in `okilum_shell_kit` (#349, #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) use okilum_shell_kit::theme_picker::ThemeActionVault;
pub(crate) use okilum_shell_kit::theme_picker::ThemePicker;
