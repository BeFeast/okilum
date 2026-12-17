//! Native harness for delimited tables (#3238). The Reader-integration tests
//! run from `tests/reader_delimited.rs` (#3983).
#[cfg(feature = "data-view-native-harness")]
use super::*;
pub(crate) use okilum_shell_viewers::reader_delimited::bind_keys;
pub(crate) use okilum_shell_viewers::reader_delimited::*;

#[cfg(feature = "data-view-native-harness")]
pub(crate) mod native_harness;
