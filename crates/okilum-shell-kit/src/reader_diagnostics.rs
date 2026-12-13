//! Pure unreadable-item attention classification and cloud-placeholder notice
//! helpers below the okilum app crate (epic #3241).

pub fn item_summary(item: &okilum_core::vault::UnreadableEntry) -> Option<&'static str> {
    if okilum_core::vault::is_note_encoding_diagnostic(item.operation, &item.error)
        || okilum_core::vault::is_cloud_placeholder_diagnostic(item.operation, &item.error)
    {
        return None;
    }
    Some(if item.operation.contains("search") {
        match item.operation {
            "persist search cache" => "Search data could not be saved.",
            "prepare search (unavailable)" => "Content search is unavailable.",
            _ => "Saved search data could not be reused.",
        }
    } else if item.operation.starts_with("watch vault") {
        "Automatic refresh is unavailable. Retry to check for changes."
    } else {
        match item.operation {
            "decode note" => "This note’s text encoding could not be read.",
            "read note" => "This note could not be read.",
            "list siblings" => "This folder could not be listed.",
            _ => "This item could not be read.",
        }
    })
}

pub fn needs_attention(item: &okilum_core::vault::UnreadableEntry) -> bool {
    item_summary(item).is_some()
}

pub fn cloud_status(count: usize) -> Option<String> {
    (count > 0).then(|| {
        format!(
            "{count} file{} still in iCloud",
            if count == 1 { "" } else { "s" }
        )
    })
}

pub fn cloud_file_operation_notice(error: &str) -> Option<&'static str> {
    (error.contains("iCloud placeholder") || error.contains("cloud placeholder is not downloaded"))
        .then_some("Download this note from iCloud first.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn encoding_damage_is_inline_even_with_legacy_cached_diagnostics() {
        use okilum_core::vault::{UnreadableEntry, DECODE_NOTE};
        for (operation, error) in [
            (DECODE_NOTE, "invalid UTF-8"),
            ("previous scan", "decode note: invalid UTF-8"),
            ("previous scan", "previous scan: decode note: invalid UTF-8"),
        ] {
            assert!(!needs_attention(&UnreadableEntry {
                path: "synthetic/Damaged.md".into(),
                operation,
                error: error.into()
            }));
        }
        assert!(needs_attention(&UnreadableEntry {
            path: "synthetic/Unavailable.md".into(),
            operation: "previous scan",
            error: "read note: Permission denied".into()
        }));
    }

    #[test]
    fn cloud_placeholder_diagnostics_never_map_to_attention_rows() {
        use okilum_core::vault::{UnreadableEntry, CLOUD_PLACEHOLDER};
        for (operation, error) in [
            (CLOUD_PLACEHOLDER, "not downloaded"),
            ("read note", "iCloud placeholder is not downloaded"),
            (
                "previous scan",
                "read note: iCloud placeholder is not downloaded",
            ),
        ] {
            let item = UnreadableEntry {
                path: "synthetic/Pending.md".into(),
                operation,
                error: error.into(),
            };
            assert_eq!(item_summary(&item), None);
            assert!(!needs_attention(&item));
        }
        let failed = UnreadableEntry {
            path: "synthetic/Pending.md".into(),
            operation: "read note",
            error: "Permission denied".into(),
        };
        assert_eq!(item_summary(&failed), Some("This note could not be read."));
        assert!(
            needs_attention(&failed),
            "real I/O failures still have an attention row"
        );
        assert_eq!(cloud_status(0), None);
        assert_eq!(cloud_status(1).as_deref(), Some("1 file still in iCloud"));
        assert_eq!(cloud_status(2).as_deref(), Some("2 files still in iCloud"));
    }

    #[test]
    fn cloud_notice_requires_a_placeholder_failure() {
        assert_eq!(
            cloud_file_operation_notice(
                "The moved note is an iCloud placeholder; download it first"
            ),
            Some("Download this note from iCloud first.")
        );
        assert_eq!(
            cloud_file_operation_notice("read note: iCloud placeholder is not downloaded"),
            Some("Download this note from iCloud first.")
        );
        assert_eq!(cloud_file_operation_notice("Permission denied"), None);
        assert_eq!(
            cloud_file_operation_notice("Destination already exists"),
            None
        );
    }
}
