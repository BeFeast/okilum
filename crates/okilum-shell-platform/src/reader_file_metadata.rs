//! Checked paths and metadata for attachment previews.
use chrono::{DateTime, FixedOffset, Local};
use std::path::{Path, PathBuf};

/// Canonicalize `rel` under `root` and ensure it stays within the vault root.
pub fn checked_path(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    let root = root.canonicalize()?;
    let path = root.join(rel).canonicalize()?;
    anyhow::ensure!(
        path.starts_with(&root),
        okilum_core::note_symlink::OUTSIDE_UNAVAILABLE
    );
    Ok(path)
}

pub struct PreviewMetadata {
    pub path: PathBuf,
    pub details: String,
    pub image: bool,
}

impl PreviewMetadata {
    pub fn load(root: &Path, rel: &str) -> anyhow::Result<Self> {
        let path = checked_path(root, rel)?;
        let metadata = std::fs::metadata(&path)?;
        anyhow::ensure!(metadata.is_file(), "Choose a file to preview");
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        Ok(Self {
            path,
            details: metadata_label(&ext, &metadata),
            image: ["svg", "png", "jpg", "jpeg", "gif", "webp", "bmp"].contains(&ext.as_str())
                || (cfg!(any(target_os = "macos", target_os = "linux", windows))
                    && ["heic", "heif"].contains(&ext.as_str())),
        })
    }
}

pub fn metadata_label(extension: &str, metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .map(|t| DateTime::<Local>::from(t).fixed_offset());
    details(
        extension,
        metadata.len(),
        modified,
        Local::now().fixed_offset(),
    )
}

pub fn details(
    extension: &str,
    bytes: u64,
    modified: Option<DateTime<FixedOffset>>,
    now: DateTime<FixedOffset>,
) -> String {
    let size = match bytes {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{:.1} KB", b as f64 / 1e3),
        1 => "1 byte".into(),
        b => format!("{b} bytes"),
    };
    let mut label = format!("{} · {size}", extension.to_uppercase());
    if let Some(modified) = modified {
        let days = (now.date_naive() - modified.date_naive()).num_days();
        let date = match days {
            0 => format!("today {}", modified.format("%H:%M")),
            1 => format!("yesterday {}", modified.format("%H:%M")),
            _ => modified.format("%-d %b %Y %H:%M").to_string(),
        };
        label.push_str(" · ");
        label.push_str(&date);
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_uses_human_size_and_local_calendar_days() {
        let now = DateTime::parse_from_rfc3339("2026-10-08T09:41:00+03:00").unwrap();
        assert_eq!(
            details("png", 1_200_000, Some(now), now),
            "PNG · 1.2 MB · today 09:41"
        );
        let yesterday = DateTime::parse_from_rfc3339("2026-10-07T23:59:00+03:00").unwrap();
        assert_eq!(
            details("svg", 1200, Some(yesterday), now),
            "SVG · 1.2 KB · yesterday 23:59"
        );
        assert_eq!(details("pdf", 12, None, now), "PDF · 12 bytes");
    }
}
