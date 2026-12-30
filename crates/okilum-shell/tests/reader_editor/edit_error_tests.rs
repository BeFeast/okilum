//! Edit and paste failure text (#1602, #4093, epic #3241).
use ::core::prelude::v1::test;
use gpui_component::input::clipboard::ClipboardReadError;
use okilum_shell::reader_editor_fixture::{edit_error_text, paste_failure_text};

#[test]
fn edit_failures_show_authored_reasons_or_plain_words() {
    use std::io::{Error as Io, ErrorKind};
    let recovery = anyhow::Error::from(Io::from(ErrorKind::PermissionDenied))
        .context(okilum_core::file_editor::RECOVERY_UNAVAILABLE);
    assert_eq!(
        edit_error_text(&recovery),
        okilum_core::file_editor::RECOVERY_UNAVAILABLE
    );
    for (kind, expected) in [
        (
            ErrorKind::PermissionDenied,
            "Okilum doesn’t have permission",
        ),
        (ErrorKind::NotFound, "This note no longer exists"),
        (
            ErrorKind::Other,
            "This note couldn’t be opened for editing.",
        ),
    ] {
        let raw = anyhow::Error::from(Io::new(kind, "Access is denied. (os error 5)"));
        let text = edit_error_text(&raw);
        assert!(text.starts_with(expected), "{text}");
        assert!(!text.contains("os error"), "{text}");
        // Positive control: stderr keeps the OS detail.
        assert!(format!("{raw:#}").contains("os error 5"));
    }
}

/// #1602: a paste that inserts nothing is never silent, except a second
/// paste while the first is still reading.
#[test]
fn paste_failures_are_explained_in_plain_words() {
    use ClipboardReadError as E;
    for error in [
        E::Unsupported,
        E::Unavailable,
        E::Cancelled,
        E::Timeout,
        E::TooLarge,
        E::InvalidUtf8,
        E::ChangedOffer,
        E::AmbiguousSeat,
        E::Io,
    ] {
        let text = paste_failure_text(&error, false).expect("explained");
        assert!(
            !text.contains("Unavailable") && !text.contains("Err"),
            "{text}"
        );
    }
    let busy = paste_failure_text(&E::Busy, false).expect("busy paste must tell the user");
    assert!(
        busy.to_ascii_lowercase().contains("paste"),
        "busy notice should mention pasting again: {busy}"
    );
    assert!(paste_failure_text(&E::Unavailable, true)
        .unwrap()
        .starts_with("Images can’t be pasted"));
    assert_eq!(
        paste_failure_text(&E::Unavailable, false),
        Some("Nothing to paste: the clipboard has no text or image.")
    );
}
