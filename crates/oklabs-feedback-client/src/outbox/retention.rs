//! Retain two checkpoints per draft and the ten most recent sent reports.
//! Never recursively remove a directory or trust filenames from draft JSON.
use super::{read_bounded, Draft, Outbox, MAX_IMAGE};
use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs, path::Path};

pub(super) const SENT_LIMIT: usize = 10;
const HISTORY: usize = 2;

pub(super) fn private_directory(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "Invalid Feedback directory"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(super) fn lock(root: &Path) -> Result<fs::File> {
    if !root.try_exists()? || root.ends_with("feedback-drafts") {
        private_directory(root)?;
    }
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(root.join(".outbox.lock"))?;
    file.lock()?;
    Ok(file)
}

#[derive(Deserialize)]
struct Attachments {
    #[serde(default)]
    images: Vec<String>,
}

pub(super) fn prune<T: DeserializeOwned>(store: &Outbox, retire: bool) -> Result<()> {
    let mut revisions = Vec::new();
    let mut images = HashSet::new();
    for entry in fs::read_dir(&store.directory)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if let Some(number) = name
            .strip_suffix(".json")
            .and_then(|s| s.parse::<u64>().ok())
        {
            ensure!(
                entry.file_type()?.is_file() && name == format!("{number}.json"),
                "Unexpected Feedback revision"
            );
            revisions.push((number, entry.path()));
        } else if name.len() == 68
            && name.ends_with(".png")
            && name.as_bytes()[..64].iter().all(u8::is_ascii_hexdigit)
        {
            ensure!(entry.file_type()?.is_file(), "Unexpected Feedback image");
            images.insert(name);
        } else if retire {
            anyhow::bail!("Unknown file in sent Feedback directory");
        }
    }
    revisions.sort_unstable_by_key(|(number, _)| *number);
    ensure!(
        revisions.last().map(|r| r.0) == Some(store.revision),
        "Feedback revision changed"
    );
    let discard = if retire {
        revisions.len()
    } else {
        revisions.len().saturating_sub(HISTORY)
    };
    let mut retained = HashSet::new();
    // Validate even superseded revisions before deleting anything. A corrupt
    // revision may be the only record of which images belong to that draft.
    for (index, (_, path)) in revisions.iter().enumerate() {
        let bytes = read_bounded(path, 128 * 1024)?;
        let draft: Draft<T> = serde_json::from_slice(&bytes)?;
        ensure!(draft.version == 1, "Unknown Feedback version");
        if retire && index + 1 == revisions.len() {
            ensure!(draft.sent, "Feedback draft is unsent");
        }
        let attachments: Attachments = serde_json::from_slice(&bytes)?;
        for name in attachments.images.into_iter().chain(draft.screenshot) {
            ensure!(images.contains(&name), "Missing Feedback image");
            if index >= discard {
                retained.insert(name);
            }
        }
    }
    images.retain(|name| !retained.contains(name));
    for name in &images {
        let bytes = read_bounded(&store.directory.join(name), MAX_IMAGE as u64)?;
        ensure!(
            format!("{:x}.png", Sha256::digest(bytes)) == *name,
            "Feedback image changed"
        );
    }
    // Oldest first: a partial retirement must never reveal an unsent revision.
    for (_, path) in &revisions[..discard] {
        fs::remove_file(path)?;
    }
    for name in images {
        fs::remove_file(store.directory.join(name))?;
    }
    if retire {
        fs::remove_dir(&store.directory)?;
    }
    Ok(())
}
