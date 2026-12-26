//! App actions shared by the Reader More menu on every platform.
#[cfg(all(unix, feature = "brain"))]
use crate::brain::app_quit::Quit;
#[cfg(not(all(unix, feature = "brain")))]
use crate::reader_app_menu::Quit;
use okilum_shell_kit::command_menu::{Command, Row};

#[cfg(all(not(windows), not(target_os = "macos")))]
const UPDATE_NOTICE: &str = "Updates come with system updates";
#[cfg(windows)]
const UPDATE_NOTICE: &str = "Windows updates are not available yet — download the new ZIP";

pub(super) fn append(rows: &mut Vec<Row>) {
    rows.extend([
        Command::new("About Okilum", show_about)
            .words("version")
            .into(),
        Command::new("Copy version info", |window, cx| {
            crate::version_info::copy(cx);
            crate::reader_toast::transient("Version info copied", window, cx);
        })
        .words("build")
        .into(),
    ]);
    #[cfg(windows)]
    rows.push(if crate::updater::available() {
        Command::new(crate::updater::action_label(), |_, cx| {
            crate::updater::activate(cx)
        })
        .words("update")
        .into()
    } else {
        Row::Note(UPDATE_NOTICE.into())
    });
    #[cfg(all(not(windows), not(target_os = "macos")))]
    rows.push(Row::Note(UPDATE_NOTICE.into()));
    rows.push(
        Command::action("Quit Okilum", Quit)
            .words("exit close")
            .into(),
    );
}

use crate::about::show_about;
