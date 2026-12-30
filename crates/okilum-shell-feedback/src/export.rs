//! Write an offline Feedback bundle: report.md, optional media, diagnostics.json.
use anyhow::{ensure, Context, Result};
use chrono::Local;
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// Root of saved Feedback reports under the app configuration directory.
pub fn feedback_root(config_base: &Path) -> PathBuf {
    config_base.join("okilum/feedback")
}

pub fn ensure_feedback_root(config_base: &Path) -> Result<PathBuf> {
    let root = feedback_root(config_base);
    fs::create_dir_all(&root).with_context(|| format!("create {}", root.display()))?;
    Ok(root)
}

/// Debug-only harness attachment path(s) (#3803, #3801).
#[cfg(debug_assertions)]
pub fn verify_attachment_path() -> Option<PathBuf> {
    verify_attachment_paths().into_iter().next()
}

#[cfg(debug_assertions)]
pub fn verify_attachment_paths() -> Vec<PathBuf> {
    std::env::var_os("OKILUM_VERIFY_FEEDBACK_ATTACH")
        .filter(|path| !path.is_empty())
        .map(|raw| {
            std::env::split_paths(&raw)
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(not(debug_assertions))]
pub fn verify_attachment_path() -> Option<PathBuf> {
    None
}

#[cfg(not(debug_assertions))]
pub fn verify_attachment_paths() -> Vec<PathBuf> {
    Vec::new()
}

#[derive(Clone, Debug)]
pub struct BundleInput {
    pub description: String,
    pub kind: &'static str,
    pub metadata: Value,
    pub screenshot: Option<Vec<u8>>,
    pub video_source: Option<PathBuf>,
    pub video_name: Option<String>,
    /// Same UTF-8 text as the multipart `log` attachment when diagnostics are included.
    pub diagnostics_text: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ExportResult {
    pub feedback_root: PathBuf,
    pub report_dir: PathBuf,
}

pub fn export_note(result: &ExportResult) -> String {
    format!(
        "Exported report to {}",
        result
            .report_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("folder")
    )
}

pub fn report_markdown(input: &BundleInput) -> String {
    let mut lines = vec![
        "# Feedback report".into(),
        String::new(),
        "## Description".into(),
        String::new(),
        input.description.clone(),
        String::new(),
        "## Kind".into(),
        String::new(),
        input.kind.into(),
        String::new(),
        "## Metadata".into(),
        String::new(),
        metadata_table(&input.metadata),
    ];
    let mut attachments = Vec::new();
    if input.screenshot.is_some() {
        attachments.push("- screenshot.png".into());
    }
    if let Some(name) = &input.video_name {
        attachments.push(format!("- {name}"));
    }
    if !attachments.is_empty() {
        lines.extend([String::new(), "## Attachments".into(), String::new()]);
        lines.extend(attachments);
    }
    lines.join("\n")
}

pub fn diagnostics_json(log: &str) -> String {
    serde_json::to_string_pretty(&json!({
        "format": "okilum.feedback-diagnostics/1",
        "log": log,
    }))
    .unwrap_or_else(|_| "{\"format\":\"okilum.feedback-diagnostics/1\",\"log\":\"\"}".into())
}

fn metadata_table(metadata: &Value) -> String {
    let mut rows = flatten_metadata(metadata);
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut table = vec!["| Field | Value |".into(), "| --- | --- |".into()];
    for (key, value) in rows {
        table.push(format!("| {key} | {value} |"));
    }
    table.join("\n")
}

fn flatten_metadata(value: &Value) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    flatten_value("", value, &mut rows);
    rows
}

fn flatten_value(prefix: &str, value: &Value, rows: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let label = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_value(&label, child, rows);
            }
        }
        Value::Array(values) => {
            let rendered = values.iter().map(value_cell).collect::<Vec<_>>().join(", ");
            rows.push((prefix.into(), rendered));
        }
        _ => rows.push((prefix.into(), value_cell(value))),
    }
}

fn value_cell(value: &Value) -> String {
    match value {
        Value::String(text) => text.replace('|', "\\|").replace('\n', " "),
        Value::Null => String::new(),
        other => other.to_string().replace('|', "\\|"),
    }
}

pub fn write_bundle(config_base: &Path, input: &BundleInput) -> Result<ExportResult> {
    let feedback_root = feedback_root(config_base);
    fs::create_dir_all(&feedback_root)
        .with_context(|| format!("create {}", feedback_root.display()))?;
    let report_dir = unique_report_dir(&feedback_root)?;
    fs::create_dir_all(&report_dir).with_context(|| format!("create {}", report_dir.display()))?;

    write_atomic(
        &report_dir.join("report.md"),
        report_markdown(input).as_bytes(),
    )?;

    if let Some(bytes) = &input.screenshot {
        ensure!(!bytes.is_empty(), "Screenshot attachment is empty");
        write_atomic(&report_dir.join("screenshot.png"), bytes)?;
    }

    if let Some(source) = &input.video_source {
        let name = input
            .video_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or("video");
        let target = report_dir.join(safe_filename(name));
        fs::copy(source, &target)
            .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
    }

    if let Some(log) = &input.diagnostics_text {
        write_atomic(
            &report_dir.join("diagnostics.json"),
            diagnostics_json(log).as_bytes(),
        )?;
    }

    Ok(ExportResult {
        feedback_root,
        report_dir,
    })
}

/// Record bundle paths and file digests for `scripts/verify` (#3803).
#[cfg(debug_assertions)]
pub fn write_verify_manifest(result: &ExportResult) -> Result<()> {
    let Some(path) = std::env::var_os("OKILUM_VERIFY_FEEDBACK_MANIFEST")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
    else {
        return Ok(());
    };
    use std::collections::BTreeMap;
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(&result.report_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            let digest = sha256_file(entry.path())?;
            files.insert(entry.file_name().to_string_lossy().into_owned(), digest);
        }
    }
    let payload = json!({
        "feedback_root": result.feedback_root,
        "report_dir": result.report_dir,
        "files": files,
    });
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec_pretty(&payload)?)?;
    Ok(())
}

#[cfg(not(debug_assertions))]
pub fn write_verify_manifest(_: &ExportResult) -> Result<()> {
    Ok(())
}

fn unique_report_dir(feedback_root: &Path) -> Result<PathBuf> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut candidate = feedback_root.join(&stamp);
    let mut suffix = 2usize;
    while candidate.exists() {
        candidate = feedback_root.join(format!("{stamp}-{suffix}"));
        suffix += 1;
    }
    Ok(candidate)
}

fn safe_filename(name: &str) -> String {
    let leaf = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let mut safe = String::with_capacity(leaf.len());
    for ch in leaf.chars() {
        safe.push(if ch.is_ascii_alphanumeric() || ".-_".contains(ch) {
            ch
        } else {
            '_'
        });
    }
    if safe.is_empty() {
        "video".into()
    } else {
        safe
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("export path has no parent directory")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn sha256_file(path: PathBuf) -> Result<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = fs::File::open(&path)?;
    let mut digest = sha2::Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}

mod hex {
    pub fn encode(bytes: impl AsRef<[u8]>) -> String {
        bytes
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}
