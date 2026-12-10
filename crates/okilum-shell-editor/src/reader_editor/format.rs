//! Pure helpers of the Reader editor's formatting commands.
pub mod fences;
pub mod pairs;

/// How many `mark` bytes run up to `at`.
pub fn run_before(text: &str, at: usize, mark: u8) -> usize {
    text.as_bytes()[..at]
        .iter()
        .rev()
        .take_while(|&&b| b == mark)
        .count()
}
