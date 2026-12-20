//! Preserve the original test paths (#4138, epic #3241).
#[cfg(any(unix, windows))]
mod reader_move_picker {
    mod tests;
}
