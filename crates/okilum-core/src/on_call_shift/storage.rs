use super::config::Profile;
use anyhow::{ensure, Context, Result};
use std::path::Path;

pub fn load_profile(state: &Path, vault: &Path) -> Result<Profile> {
    let path = profile_path(state, vault);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Profile::synthetic_pilot());
        }
        Err(error) => return Err(error.into()),
    };
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(256 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 256 * 1024, "On-call profile exceeds 256 KiB");
    let profile: Profile =
        serde_json::from_slice(&bytes).context("Cannot decode on-call profile")?;
    profile.validate()?;
    Ok(profile)
}

pub fn save_profile(state: &Path, vault: &Path, profile: &Profile) -> Result<()> {
    profile.validate()?;
    let directory = state.join("on-call-shift");
    std::fs::create_dir_all(&directory)?;
    let path = profile_path(state, vault);
    let bytes = serde_json::to_vec_pretty(profile)?;
    ensure!(bytes.len() <= 256 * 1024, "On-call profile exceeds 256 KiB");
    let mut temp = tempfile::NamedTempFile::new_in(&directory)?;
    use std::io::Write;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|error| error.error)?;
    Ok(())
}

fn profile_path(state: &Path, vault: &Path) -> std::path::PathBuf {
    state
        .join("on-call-shift")
        .join(format!("{}.json", crate::remote_log::vault_scope(vault)))
}
