//! reader_files integration harness (#4100, epic #3241).

mod reader_files {
    mod live {
        mod native_tests;
    }
    mod tests;
}

#[path = "support/reader_temp.rs"]
mod reader_temp;
