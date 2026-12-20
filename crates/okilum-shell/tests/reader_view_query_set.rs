//! reader_view_query_set integration harness (#4110, epic #3241).

#![cfg(unix)]

#[path = "support/reader_temp.rs"]
mod reader_temp;

mod reader_view_query {
    mod set {
        mod tests;
    }
}
