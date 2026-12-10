//! Strict decoding for local text display. Decoded text is never a write base.
use std::{borrow::Cow, fmt, io};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf16,
    Unsupported,
}

impl TextEncoding {
    pub fn read_only(self) -> bool {
        self != Self::Utf8
    }

    pub fn notice(self) -> &'static str {
        match self {
            Self::Utf8 => "",
            Self::Utf16 => UTF16_READ_ONLY,
            Self::Unsupported => "This note is read-only. Repair replaces unreadable characters and keeps the original in Note history.",
        }
    }
}

pub const UTF16_READ_ONLY: &str = "UTF-16 file is read-only. Save it as UTF-8 to edit.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Unsupported,
    MalformedUtf16,
}

impl DecodeError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unsupported => "Unsupported text encoding. Use UTF-8 or UTF-16 with a BOM.",
            Self::MalformedUtf16 => {
                "Unreadable text encoding. This file contains malformed UTF-16."
            }
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for DecodeError {}

impl From<DecodeError> for io::Error {
    fn from(error: DecodeError) -> Self {
        Self::new(io::ErrorKind::InvalidData, error)
    }
}

pub(crate) fn has_utf16_bom(bytes: &[u8]) -> bool {
    matches!(bytes, [0xff, 0xfe, ..] | [0xfe, 0xff, ..])
}

pub(crate) fn display(bytes: &[u8]) -> (Cow<'_, str>, TextEncoding) {
    decode(bytes)
        .unwrap_or_else(|error| (Cow::Borrowed(error.message()), TextEncoding::Unsupported))
}

pub fn decode(bytes: &[u8]) -> Result<(Cow<'_, str>, TextEncoding), DecodeError> {
    decode_prefix(bytes, false)
}

/// For a byte-bounded preview, allow only an incomplete final character.
pub fn decode_prefix(
    bytes: &[u8],
    truncated: bool,
) -> Result<(Cow<'_, str>, TextEncoding), DecodeError> {
    if bytes.starts_with(b"\xff\xfe\0\0") || bytes.starts_with(b"\0\0\xfe\xff") {
        return Err(DecodeError::Unsupported);
    }
    if has_utf16_bom(bytes) {
        let (pairs, remainder) = bytes[2..].as_chunks::<2>();
        if !truncated && !remainder.is_empty() {
            return Err(DecodeError::MalformedUtf16);
        }
        let read_unit = if bytes[0] == 0xff {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        let mut pairs = pairs.iter().copied();
        if truncated
            && pairs
                .clone()
                .next_back()
                .is_some_and(|pair| (0xd800..=0xdbff).contains(&read_unit(pair)))
        {
            pairs.next_back();
        }
        let text = char::decode_utf16(pairs.map(read_unit))
            .collect::<Result<String, _>>()
            .map_err(|_| DecodeError::MalformedUtf16)?;
        return Ok((Cow::Owned(text), TextEncoding::Utf16));
    }
    // NUL is accepted by UTF-8 validators but commonly indicates binary data
    // or BOM-less UTF-16. Never guess the byte order of unmarked input.
    if memchr::memchr(0, bytes).is_some() {
        return Err(DecodeError::Unsupported);
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).expect("valid prefix")
        }
        Err(_) => return Err(DecodeError::Unsupported),
    };
    Ok((Cow::Borrowed(text), TextEncoding::Utf8))
}

/// Ordinary editor inputs must be lossless UTF-8, including any UTF-8 BOM.
pub(crate) fn editable_utf8(bytes: Vec<u8>) -> anyhow::Result<String> {
    anyhow::ensure!(!has_utf16_bom(&bytes), UTF16_READ_ONLY);
    anyhow::ensure!(
        memchr::memchr(0, &bytes).is_none(),
        "Unsupported text encoding"
    );
    String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("Only lossless UTF-8 source editing is supported"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str, little_endian: bool) -> Vec<u8> {
        let mut bytes = if little_endian {
            vec![0xff, 0xfe]
        } else {
            vec![0xfe, 0xff]
        };
        bytes.extend(text.encode_utf16().flat_map(|unit| {
            if little_endian {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            }
        }));
        bytes
    }

    #[test]
    fn decodes_both_byte_orders_and_surrogate_pairs() {
        let text = "# Привет 🌍\r\n\nsecond line\n";
        for little_endian in [true, false] {
            let bytes = utf16(text, little_endian);
            let (decoded, encoding) = decode(&bytes).unwrap();
            assert_eq!(decoded, text);
            assert_eq!(encoding, TextEncoding::Utf16);
        }
    }

    #[test]
    fn rejects_malformed_or_unmarked_input() {
        for bytes in [
            b"\xff\xfeA".as_slice(),
            b"\xff\xfe\x00\xd8",
            b"\xfe\xff\xdc\x00",
            b"\xfe\xff\xd8\x00\x00a",
        ] {
            assert_eq!(decode(bytes), Err(DecodeError::MalformedUtf16));
            assert!(DecodeError::MalformedUtf16
                .message()
                .contains("malformed UTF-16"));
        }
        for bytes in [
            b"\x81\xff\x80".as_slice(),
            b"a\0b\0",
            b"\0a\0b",
            b"\xff\xfe\0\0a\0\0\0",
            b"\0\0\xfe\xff",
        ] {
            assert_eq!(decode(bytes), Err(DecodeError::Unsupported));
            assert!(DecodeError::Unsupported
                .message()
                .contains("Unsupported text encoding"));
        }
    }

    #[test]
    fn a_bounded_preview_ignores_only_the_character_split_by_the_bound() {
        for little_endian in [true, false] {
            let bytes = utf16("a🌍b", little_endian);
            for limit in [5, 6, 7] {
                let (text, encoding) = decode_prefix(&bytes[..limit], true).unwrap();
                assert_eq!(text, "a");
                assert_eq!(encoding, TextEncoding::Utf16);
            }
            let mut malformed = utf16("ab🌍", little_endian);
            malformed[2..4].copy_from_slice(&utf16("🌍", little_endian)[4..6]);
            assert_eq!(
                decode_prefix(&malformed[..8], true),
                Err(DecodeError::MalformedUtf16)
            );
        }
    }

    #[test]
    fn vault_reader_search_and_editing_share_a_read_only_source() {
        use crate::{
            file_editor::FileEditor,
            vault::{warm, Vault},
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let text = "# Decoded Привет 🌍\n\nlanternmeadow [[target]]\n";
        std::fs::write(root.join("target.md"), "# Target\n").unwrap();
        for (rel, little_endian) in [("Little.md", true), ("Big.md", false)] {
            std::fs::write(root.join(rel), utf16(text, little_endian)).unwrap();
        }
        let (vault, snapshot, _) = warm::reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        let cache = temp.path().join("cache");
        warm::save_provisional(&snapshot, &vault, &cache, Some("Little.md")).unwrap();
        let warm = warm::Snapshot::load(&cache, &root).unwrap();
        let startup = warm::StartupSnapshot::load(&cache, &root).unwrap();
        let cold = Vault::scan(&root).unwrap();
        assert!(cold.inventory_complete && vault.inventory_complete);
        assert_eq!(vault.backlinks("target.md").len(), 2);
        let docs = snapshot
            .search_documents(&vault.notes, false, &mut || Ok(()))
            .unwrap()
            .0;
        let searcher = crate::Searcher::build(&cold, &temp.path().join("search")).unwrap();
        assert_eq!(searcher.search("lanternmeadow", 10).unwrap().len(), 2);
        assert_eq!(startup.source("Little.md").as_deref(), Some(text));
        for (rel, little_endian) in [("Little.md", true), ("Big.md", false)] {
            let path = root.join(rel);
            let bytes = utf16(text, little_endian);
            assert_eq!(cold.read_note(rel).unwrap(), text);
            assert_eq!(cold.note_encoding(rel), TextEncoding::Utf16);
            assert_eq!(warm.vault().note_encoding(rel), TextEncoding::Utf16);
            assert_eq!(startup.vault().note_encoding(rel), TextEncoding::Utf16);
            assert_eq!(snapshot.source_bytes(rel).unwrap(), bytes);
            assert_eq!(warm.display_title(rel), Some("Decoded Привет 🌍"));
            assert_eq!(docs.iter().find(|doc| doc.path == rel).unwrap().text, text);
            let document = crate::render::reader_document(&vault, rel).unwrap();
            assert!(document.original_body.contains("Привет 🌍"));
            assert!(document.encoding.read_only());
            let drafts = temp.path().join("drafts");
            let refused = FileEditor::open(&path, &drafts)
                .err()
                .expect("read-only encoding");
            assert!(format!("{refused:#}").contains("UTF-16 file is read-only"));
            assert!(FileEditor::repair_encoding(&path, &drafts).is_err());
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn utf8_bom_is_hidden_in_markdown_and_preserved_by_editor_reads() {
        let bytes = b"\xef\xbb\xbf# Heading\r\n";
        let (text, encoding) = decode(bytes).unwrap();
        assert_eq!(encoding, TextEncoding::Utf8);
        let vault = crate::Vault::from_note_paths(["Heading.md".into()]);
        let note = crate::render::reader_document_from_source(&vault, "Heading.md", &text);
        assert!(note.rendered.starts_with("# Heading"));
        assert_eq!(note.canonical_source.as_bytes(), bytes);
        assert_eq!(editable_utf8(bytes.to_vec()).unwrap().as_bytes(), bytes);
    }
}
