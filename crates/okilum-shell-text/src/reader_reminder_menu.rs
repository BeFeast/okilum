//! Pure reminder date formatting and source-editor context menu entries
//! extracted from `okilum-shell::reader_reminder` (epic #3241).

/// `Sun, 1 Nov 2026`: the resolved date, so the user sees what a year-less
/// selection became before choosing it.
pub fn date_label(date: time::Date) -> String {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {} {} {}",
        DAYS[date.weekday().number_days_from_monday() as usize],
        date.day(),
        MONTHS[date.month() as usize - 1],
        date.year()
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    GoToDefinition,
    ShowCodeActions,
    Cut,
    Copy,
    Paste,
    PastePlain,
    PasteTitledLink,
    PasteFromJira,
    SelectAll,
    CopyLinkToLine,
    Remind,
    OpenBlockExternally,
    StopBlockExternally,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Item {
        label: String,
        disabled: bool,
        command: Command,
    },
    Separator,
}

/// The source editor's context menu as plain data. `Editor::context_menu`
/// replaces the built-in menu, so its items are reproduced from the same
/// capabilities; the reminder entry follows when the selection is a whole date.
pub fn editor_entries(
    capabilities: &gpui_base::input::InputContextMenuCapabilities,
    clipboard: bool,
    date: Option<time::Date>,
    code_block: Option<(bool, &str)>,
) -> Vec<Entry> {
    let item = |label: &str, disabled, command| Entry::Item {
        label: label.into(),
        disabled,
        command,
    };
    let enabled = !capabilities.is_disabled();
    let editable = enabled && !capabilities.is_readonly();
    let mut entries = Vec::new();
    // Language-server items appear only where a server provides them; notes
    // never have one, so the menu shows text actions only (#1010).
    if capabilities.is_code_editor() && capabilities.has_definition() {
        entries.push(item("Go to Definition", !enabled, Command::GoToDefinition));
    }
    if capabilities.is_code_editor() && capabilities.has_code_actions() {
        entries.push(item(
            "Show Code Actions",
            !editable,
            Command::ShowCodeActions,
        ));
    }
    if !entries.is_empty() {
        entries.push(Entry::Separator);
    }
    entries.push(item(
        "Cut",
        !(editable && capabilities.is_copyable()),
        Command::Cut,
    ));
    entries.push(item("Copy", !capabilities.is_copyable(), Command::Copy));
    entries.push(item("Paste", !(editable && clipboard), Command::Paste));
    // #1611: the other paste commands, beside Paste.
    entries.push(item(
        "Paste as Plain Text",
        !(editable && clipboard),
        Command::PastePlain,
    ));
    entries.push(item(
        "Paste as Titled Link",
        !(editable && clipboard),
        Command::PasteTitledLink,
    ));
    entries.push(item(
        "Paste as Markdown from Jira",
        !(editable && clipboard),
        Command::PasteFromJira,
    ));
    entries.push(Entry::Separator);
    entries.push(item("Select All", false, Command::SelectAll));
    entries.push(Entry::Separator);
    entries.push(item("Copy link to line", false, Command::CopyLinkToLine));
    // #1993: the caret's fenced code block, in a real editor.
    if let Some((open, editor)) = code_block {
        entries.push(Entry::Separator);
        entries.push(item(
            &format!("Open block in {editor}"),
            !editable,
            Command::OpenBlockExternally,
        ));
        if open {
            entries.push(item(
                "Stop external editing",
                false,
                Command::StopBlockExternally,
            ));
        }
    }
    if let Some(date) = date {
        entries.push(Entry::Separator);
        entries.push(item(
            &format!("Remind me on {}", date_label(date)),
            false,
            Command::Remind,
        ));
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui_base::input::InputContextMenuCapabilities as Capabilities;
    use time::macros::date;

    #[test]
    fn label_shows_weekday_month_and_year() {
        assert_eq!(date_label(date!(2026 - 11 - 01)), "Sun, 1 Nov 2026");
        assert_eq!(date_label(date!(2027 - 01 - 31)), "Sun, 31 Jan 2027");
        assert_eq!(date_label(date!(2026 - 12 - 07)), "Mon, 7 Dec 2026");
    }

    fn labels(entries: &[Entry]) -> Vec<(String, bool)> {
        entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Item {
                    label, disabled, ..
                } => Some((label.clone(), *disabled)),
                Entry::Separator => None,
            })
            .collect()
    }

    #[test]
    fn builtin_items_follow_the_editor_capabilities() {
        // A note editor is a code editor without a language server (#1010).
        let editor = Capabilities::new().code_editor(true).selection(true);
        let plain = labels(&editor_entries(&editor, true, None, None));
        let names: Vec<_> = plain.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(
            names,
            [
                "Cut",
                "Copy",
                "Paste",
                "Paste as Plain Text",
                "Paste as Titled Link",
                "Paste as Markdown from Jira",
                "Select All",
                "Copy link to line"
            ]
        );
        assert_ne!(
            editor_entries(&editor, true, None, None).first(),
            Some(&Entry::Separator),
            "no leading separator without server items"
        );
        // Positive control: a server's capabilities bring the items back.
        let served = editor.go_to_definition(true).code_actions(true);
        let served = labels(&editor_entries(&served, true, None, None));
        let names: Vec<_> = served.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(
            names,
            [
                "Go to Definition",
                "Show Code Actions",
                "Cut",
                "Copy",
                "Paste",
                "Paste as Plain Text",
                "Paste as Titled Link",
                "Paste as Markdown from Jira",
                "Select All",
                "Copy link to line"
            ]
        );
        assert!(served.contains(&("Go to Definition".into(), false)));
        assert!(plain.contains(&("Copy".into(), false)));
        assert!(plain.contains(&("Cut".into(), false)));
        assert!(plain.contains(&("Paste".into(), false)));

        // No selection or clipboard disables the matching items; read-only
        // rejects what would change the text.
        let idle = labels(&editor_entries(
            &Capabilities::new().code_editor(true),
            false,
            None,
            None,
        ));
        for name in ["Cut", "Copy", "Paste"] {
            assert!(idle.contains(&(name.into(), true)), "{name} disabled");
        }
        let readonly = Capabilities::new().selection(true).readonly(true);
        let readonly = labels(&editor_entries(&readonly, true, None, None));
        assert!(readonly.contains(&("Cut".into(), true)));
        assert!(readonly.contains(&("Paste".into(), true)));
        assert!(readonly.contains(&("Copy".into(), false)));
        assert!(!readonly
            .iter()
            .any(|(label, _)| label == "Go to Definition"));
    }

    #[test]
    fn a_date_adds_exactly_one_reminder_entry_at_the_end() {
        let editor = Capabilities::new().code_editor(true).selection(true);
        let without = editor_entries(&editor, true, None, None);
        let with = editor_entries(&editor, true, Some(date!(2026 - 11 - 01)), None);
        assert_eq!(with[..without.len()], without[..]);
        assert_eq!(with.len(), without.len() + 2);
        assert_eq!(with[with.len() - 2], Entry::Separator);
        assert_eq!(
            with.last(),
            Some(&Entry::Item {
                label: "Remind me on Sun, 1 Nov 2026".into(),
                disabled: false,
                command: Command::Remind,
            })
        );
    }

    /// #1993: a caret in a code block adds «Open block in …», and «Stop
    /// external editing» while the block is open; nothing outside a block.
    #[test]
    fn a_code_block_adds_the_external_editor_entries() {
        let editor = Capabilities::new().code_editor(true).selection(true);
        let without = editor_entries(&editor, true, None, None);
        let closed = editor_entries(&editor, true, None, Some((false, "Zed")));
        assert_eq!(closed[..without.len()], without[..], "positive control");
        assert_eq!(
            closed[without.len()..],
            [
                Entry::Separator,
                Entry::Item {
                    label: "Open block in Zed".into(),
                    disabled: false,
                    command: Command::OpenBlockExternally,
                }
            ]
        );
        let open = labels(&editor_entries(&editor, true, None, Some((true, "Zed"))));
        assert!(open.contains(&("Stop external editing".into(), false)));
        let readonly = Capabilities::new().readonly(true);
        let readonly = labels(&editor_entries(&readonly, true, None, Some((false, "Zed"))));
        assert!(readonly.contains(&("Open block in Zed".into(), true)));
    }
}
