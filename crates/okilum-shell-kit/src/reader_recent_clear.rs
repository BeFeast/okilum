//! Pure «Clear recent notes» command-matching helper below the okilum app crate (epic #3241).

/// The palette's «Clear recent notes» command is offered for these typed
/// words, from «clear» on: a shorter query is looking for a note.
pub fn command_matches(query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.starts_with("clear")
        && ["clear recent notes", "clear recents"]
            .iter()
            .any(|command| command.starts_with(&query))
}

#[cfg(test)]
mod tests {
    use super::command_matches;

    #[test]
    fn the_command_answers_to_its_name_not_to_a_prefix_of_a_note() {
        for query in [
            "clear",
            "Clear rec",
            "clear recent notes",
            " clear recents ",
        ] {
            assert!(command_matches(query), "{query}");
        }
        for query in [
            "",
            "c",
            "cl",
            "recent",
            "clearance",
            "clear notes",
            "clear x",
        ] {
            assert!(!command_matches(query), "{query}");
        }
    }
}
