//! Shared `okilum::*` GPUI actions and key constants used across shell crates
//! (#3237, epic #3241). Action names remain `okilum::*` so user keymaps and
//! the action inventory golden list are unchanged.

gpui::actions!(
    okilum,
    [
        Dismiss,
        DismissManagerModel,
        FindInNote,
        FindNext,
        FindPrev,
        ToggleSoftWrap,
        CopyFileContent,
        CopyViewerImage,
        CanvasFit,
        CanvasZoomIn,
        CanvasZoomOut,
        ArchiveExtractSelected,
        ArchiveExtractAll,
        ExpandDrawing,
        OpenDrawingExternally,
        CopyDrawingDetails,
        ShowDrawingDetails,
        PdfZoomIn,
        PdfZoomOut,
        PdfZoomFit,
        FormatCode,
        ValidateCode,
        RepairCode,
    ]
);

/// Open in terminal (#2837). Not Win+Alt+T on Windows: the Xbox Game Bar
/// shows or hides its recording timer there and the key never reaches Okilum
/// (#3134). Not Ctrl+Shift+U, which is Reveal (#3133), nor Ctrl+Shift+T,
/// which is Paragraph, nor Ctrl+Shift+A, which is Open in default editor and
/// took the key from this command (#4333). No Ctrl+Shift letter is left (B is
/// the Pinyin emoji panel and I the debug inspector), and Alt+T is New draft of
/// type: C is for console.
pub const OPEN_IN_TERMINAL_KEY_WINDOWS: &str = "alt-c";
pub const OPEN_IN_TERMINAL_KEY: &str = if cfg!(windows) {
    OPEN_IN_TERMINAL_KEY_WINDOWS
} else {
    "alt-cmd-t"
};

/// Tree shortcuts (#410) work while the folder tree has focus. Arrow keys
/// keep their modifiers on macOS, so these strings are what a Mac reports.
pub const TREE_EXPAND_SUBTREE_KEY: &str = "alt-right";
pub const TREE_COLLAPSE_SUBTREE_KEY: &str = "alt-left";

/// ⌘⇧E / Ctrl+Shift+E (#916). Letters keep shift on macOS (only shifted
/// punctuation is rewritten, see `HIDDEN_FILES_KEY_MAC`), so one string fits.
pub const LIVE_PREVIEW_KEY: &str = "secondary-shift-e";

/// X11/Wayland may report the press either way: `.` with shift, or `>`.
pub const HIDDEN_FILES_KEYS: [&str; 2] = ["ctrl-shift-.", "ctrl->"];
/// macOS reports shifted punctuation as the shifted character with shift
/// cleared, so `cmd-shift-.` never matches; ⇧⌘. arrives as `cmd->` (#395).
pub const HIDDEN_FILES_KEY_MAC: &str = "cmd->";
