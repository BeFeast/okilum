//! reader_single_folder_watch integration harness (#4110, epic #3241).

#[path = "support/reader_temp.rs"]
mod reader_temp;

mod reader_files {
    mod single_folder_watch {
        mod tests;
    }
}
