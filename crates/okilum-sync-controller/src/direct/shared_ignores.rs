//! One synced policy, included before a byte-preserved device-local block.
//! The policy file is durable canonical data; local includes are rebuildable.
use super::*;
use globset::GlobBuilder;

#[cfg(unix)]
mod files;
#[cfg(windows)]
#[path = "shared_ignores/files_windows.rs"]
mod files;
use files::Files;
const LIMIT: usize = 65536;
pub const POLICY_PATH: &str = ".okilum/sync-ignore";
pub(super) const INCLUDE: &str = "#include .okilum/sync-ignore";
const LOCAL_HEADER: &str =
    "#include .okilum/sync-ignore\n// Local exclusions on this computer; preserved by Okilum.\n";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IgnorePreview {
    vault: ExistingVault,
    policy: Option<Vec<u8>>,
    local: Option<Vec<u8>>,
    pub text: String,
    pub local_text: String,
    pub proposed_local: String,
}
pub fn validate(text: &str) -> Result<()> {
    ensure!(
        text.len() <= LIMIT && text.lines().count() <= 1024,
        "Shared ignore policy exceeds the limit"
    );
    let rules = rules(text);
    ensure!(
        create_ignores::lines()
            .iter()
            .all(|p| rules.contains(&p.as_str())),
        "Shared policy must retain the index, save/create staging and worktree exclusions"
    );
    for line in rules {
        ensure!(
            line.len() <= 4096
                && !line.chars().any(char::is_control)
                && !line.starts_with('#')
                && !line.contains('!'),
            "Shared policy includes and negations need separate review"
        );
        let mut pattern = line;
        let mut insensitive = false;
        loop {
            if let Some(rest) = pattern.strip_prefix("(?i)") {
                insensitive = true;
                pattern = rest;
            } else if let Some(rest) = pattern.strip_prefix("(?d)") {
                pattern = rest;
            } else {
                break;
            }
        }
        let pattern = pattern.trim_start_matches('/').trim_end_matches('/');
        ensure!(
            !pattern.is_empty()
                && !pattern.contains("..")
                && !pattern.contains('\\')
                && !pattern.contains("(?"),
            "Unsupported shared ignore pattern"
        );
        let matcher = GlobBuilder::new(pattern)
            .literal_separator(true)
            .case_insensitive(insensitive)
            .build()?
            .compile_matcher();
        let own = if pattern.contains('/') {
            matcher.is_match(POLICY_PATH)
        } else {
            matcher.is_match(".okilum") || matcher.is_match("sync-ignore")
        };
        ensure!(
            !own,
            "Shared policy must not exclude its own .okilum/sync-ignore file"
        );
    }
    Ok(())
}
fn rules(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("//"))
        .collect()
}
/// Okilum's own recorded local bytes may gain the include when every rule in
/// them is already a rule of the synced policy: the include then adds only
/// that policy and no local rule changes meaning. This covers the generated
/// standard block and a receiver's copy of the source's policy (#3764),
/// including a copy recorded before the staging rule existed: the validated
/// policy supplies the standard exclusions it lacks.
fn upgradable(local: &[u8], expected: &[u8], policy: &[u8]) -> bool {
    let (Ok(text), Ok(policy)) = (std::str::from_utf8(local), std::str::from_utf8(policy)) else {
        return false;
    };
    let (local_rules, policy) = (rules(text), rules(policy));
    local == expected
        && !text.contains('\r')
        && has_standard_rules(&policy)
        && local_rules.iter().all(|rule| policy.contains(rule))
}
fn has_standard_rules(policy: &[&str]) -> bool {
    create_ignores::lines()
        .iter()
        .all(|rule| policy.contains(&rule.as_str()))
}
/// Legacy exclusions must never disappear when proposing a new fleet policy.
/// Metadata inspection only; existing policies bypass template resolution.
fn require_current_template_location(root: &Path) -> Result<()> {
    match std::fs::symlink_metadata(root.join("_Schema/stignore.template")) {
        Ok(_) => anyhow::bail!("Move _Schema/stignore.template to @Schema/stignore.template before creating a shared ignore policy. Existing saved policies and local .stignore are unchanged."),
        Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(()),
        Err(error) => Err(error).context("Cannot check the legacy shared ignore template; review it before creating a shared policy"),
    }
}

fn default_text(template: Option<&[u8]>) -> Result<String> {
    let local = std::str::from_utf8(template.unwrap_or_default())?;
    ensure!(
        !local
            .lines()
            .any(|s| s.trim_start().starts_with("#include")),
        "Review existing includes before creating a shared policy"
    );
    let text = format!(
        "{}\n.git\n/.obsidian\n.obsidian/workspace*.json\n\n{}",
        create_ignores::lines().join("\n"),
        local
    );
    validate(&text)?;
    Ok(text)
}
fn included(local: &[u8]) -> Result<bool> {
    let text = std::str::from_utf8(local)?;
    let includes: Vec<_> = text
        .lines()
        .filter(|s| s.trim_start().starts_with("#include"))
        .collect();
    ensure!(
        includes.is_empty() || includes == [INCLUDE] && text.lines().next() == Some(INCLUDE),
        "Local ignore includes differ; review before changing anything"
    );
    Ok(!includes.is_empty())
}
fn proposed(local: Option<&[u8]>) -> Result<Vec<u8>> {
    let local = local.unwrap_or_default();
    if included(local)? {
        return Ok(local.to_vec());
    }
    let mut after = LOCAL_HEADER.as_bytes().to_vec();
    after.extend_from_slice(local);
    ensure!(
        after.len() <= LIMIT,
        "Local ignore policy exceeds the limit"
    );
    Ok(after)
}
pub(super) fn shared_source(
    path: &Path,
    identity: (u64, u64),
    local: &[String],
) -> Result<Option<Vec<u8>>> {
    let text = local.join("\n");
    if !included(text.as_bytes())? {
        return Ok(None);
    }
    let data = Files::open(path, identity)?
        .policy()?
        .context("Shared ignore include file missing")?;
    validate(std::str::from_utf8(&data)?)?;
    Ok(Some(data))
}
pub(super) fn validate_source_file(path: &Path) -> Result<Vec<u8>> {
    let root = existing::VaultRoot::open(path)?;
    let files = Files::open(path, root.identity()?)?;
    let local = files.local()?.context("Local ignore file missing")?;
    ensure!(included(&local)?, "Shared ignore include missing");
    let policy = files
        .policy()?
        .context("Shared ignore include file missing")?;
    validate(std::str::from_utf8(&policy)?)?;
    Ok(local)
}
pub(super) fn seed(path: &Path, identity: (u64, u64), bytes: &[u8]) -> Result<()> {
    validate(std::str::from_utf8(bytes)?)?;
    let files = Files::open(path, identity)?;
    match files.policy()? {
        Some(existing) => ensure!(
            existing == bytes,
            "Receiving shared policy changed; review required"
        ),
        None => files.publish_policy(None, bytes)?,
    }
    Ok(())
}

impl Controller {
    pub(super) fn record_ignore_policy(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.record_source_ignore_policy(path, bytes)?;
        self.record_transfer_ignore_policy(path, bytes)
    }
    fn ignore_binding(&self, path: &Path) -> Result<ExistingVault> {
        self.check()?;
        let fresh = inspect_existing(&self.configuration_paths()?, path)?;
        ensure!(
            self.shared
                .db
                .lock()
                .unwrap()
                .attached
                .iter()
                .any(|v| existing::same_binding(v, &fresh)),
            "Shared ignore requires a freshly verified attached vault"
        );
        Ok(fresh)
    }
    fn ignore_preview(&self, path: &Path) -> Result<IgnorePreview> {
        let vault = self.ignore_binding(path)?;
        let files = Files::open(
            &vault.path,
            vault
                .root_identity
                .context("Ignore vault identity missing")?,
        )?;
        let policy = files.policy()?;
        let local = files.local()?;
        let text = match &policy {
            Some(bytes) => {
                let text = std::str::from_utf8(bytes)?;
                text.to_owned()
            }
            None => default_text(files.template()?.as_deref())?,
        };
        let after = proposed(local.as_deref())?;
        Ok(IgnorePreview {
            vault,
            text,
            local_text: String::from_utf8(local.clone().unwrap_or_default())?,
            proposed_local: String::from_utf8(after)?,
            policy,
            local,
        })
    }
    pub fn preview_ignore_policy(&self, path: &Path) -> Result<IgnorePreview> {
        let _guard = self.shared.transfer_lock.lock().unwrap();
        self.ignore_preview(path)
    }
    pub fn apply_ignore_policy(&self, preview: &IgnorePreview, text: &str) -> Result<Snapshot> {
        self.apply_ignore_policy_checked(preview, text, || Ok(()))
    }
    pub fn apply_ignore_policy_checked(
        &self,
        preview: &IgnorePreview,
        text: &str,
        check: impl Fn() -> Result<()>,
    ) -> Result<Snapshot> {
        check()?;
        let _guard = self.shared.transfer_lock.lock().unwrap();
        validate(text)?;
        let fresh = self.ignore_preview(&preview.vault.path)?;
        // #3764: background ignore loops skip a read-only archive; an explicit
        // save refuses it, or an unverifiable lifecycle, whatever the
        // filesystem permissions allow.
        crate::admission::ensure_writable_lifecycle(&fresh.vault.path)?;
        ensure!(
            existing::same_binding(&fresh.vault, &preview.vault)
                && fresh.policy == preview.policy
                && fresh.local == preview.local
                && fresh.text == preview.text,
            "Ignore policy or local rules changed since preview; refresh before saving"
        );
        let files = Files::open(
            &fresh.vault.path,
            fresh
                .vault
                .root_identity
                .context("Ignore root identity missing")?,
        )?;
        self.check()?;
        check()?;
        files.publish_policy(fresh.policy.as_deref(), text.as_bytes())?;
        self.check()?;
        ensure!(
            files.local()? == fresh.local,
            "Local rules changed before adding the include; preserved for review"
        );
        check()?;
        files.publish_local(fresh.local.as_deref(), fresh.proposed_local.as_bytes())?;
        let api = fresh.vault.daemon.connect()?;
        check_daemon(&api, &fresh.vault.folder_id)?;
        api.scan(&fresh.vault.folder_id)?;
        ensure!(
            files.policy()?.as_deref() == Some(text.as_bytes())
                && files.local()?.as_deref() == Some(fresh.proposed_local.as_bytes()),
            "Shared ignore readback changed; refresh to review"
        );
        self.record_ignore_policy(&fresh.vault.path, fresh.proposed_local.as_bytes())?;
        self.snapshot()
    }
    fn verify_policy_revision(&self, vault: &ExistingVault, policy: &[u8]) -> Result<()> {
        use sha2::{Digest, Sha256};
        let hash = format!("{:x}", Sha256::digest(policy));
        let api = vault.daemon.connect()?;
        check_daemon(&api, &vault.folder_id)?;
        let changed = self
            .shared
            .policy_revisions
            .lock()
            .unwrap()
            .get(&vault.path)
            != Some(&hash);
        if changed {
            api.scan(&vault.folder_id)?;
            self.shared
                .policy_revisions
                .lock()
                .unwrap()
                .insert(vault.path.clone(), hash);
        }
        Ok(())
    }
    /// Deterministic replay: a synced valid policy can upgrade only exact
    /// generated local bytes, or acknowledge our exact include+old-witness result.
    pub(super) fn reconcile_shared_ignore(
        &self,
        path: &Path,
        identity: (u64, u64),
        expected: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        let files = Files::open(path, identity)?;
        let Some(policy) = files.policy()? else {
            ensure!(
                !included(files.local()?.as_deref().unwrap_or_default())?,
                "Shared ignore include file is missing; restore it before Sync can continue"
            );
            return Ok(None);
        };
        validate(std::str::from_utf8(&policy)?)?;
        let local = files
            .local()?
            .context("Local ignores disappeared; review required")?;
        let after = proposed(Some(expected))?;
        // #3764: no rescan or file write for an archive or an unverifiable
        // lifecycle; the loops already skip a confirmed archive.
        crate::admission::ensure_writable_lifecycle(path)?;
        if local == after {
            let vault = self.ignore_binding(path)?;
            self.verify_policy_revision(&vault, &policy)?;
            return Ok((local != expected).then_some(local));
        }
        ensure!(upgradable(&local, expected, &policy),
            "Local .stignore differs from the shared policy; review its exact bytes before adding an include");
        let vault = self.ignore_binding(path)?;
        self.check()?;
        files.publish_local(Some(&local), &after)?;
        self.verify_policy_revision(&vault, &policy)?;
        ensure!(
            files.policy()?.as_deref() == Some(policy.as_slice())
                && files.local()?.as_deref() == Some(after.as_slice()),
            "Shared ignore propagation readback changed"
        );
        Ok(Some(after))
    }
}
/// #3764 fixture: a source's device-local block recorded on a receiver before
/// the staging rule existed (29 lines, LF, one trailing LF, no include).
#[cfg(all(test, unix))]
pub(super) fn pre_staging_copy() -> String {
    [
        "// Synced vault: Syncthing ignore rules, copied to every device.",
        "// Edit the template, then copy it to every device.",
        "",
        "// Okilum: derived index and in-flight safe-save files stay per machine.",
        ".okilum-index",
        ".okilum-save-*",
        "// Index of an older app. Never sync.",
        ".legacy-index",
        "",
        "// Editor app state is not synced.",
        "/.obsidian",
        ".obsidian/workspace*.json",
        "",
        "// Agent worktrees and local settings stay per machine.",
        "/.claude/worktrees",
        "**/.claude/worktrees",
        "/.claude/settings.local.json",
        "",
        "// Git metadata stays local.",
        ".git",
        "",
        "// OS and sync artefacts",
        "(?d).DS_Store",
        "(?d)._*",
        "*.icloud",
        "*.sync-conflict-*",
        "",
        "// Large media stays per machine.",
        "/media-cache",
    ]
    .map(|line| format!("{line}\n"))
    .concat()
}
/// #3764 fixture: the shared policy that carries every rule of that block.
#[cfg(all(test, unix))]
pub(super) fn shared_policy() -> String {
    let mut policy = String::from("// Shared vault exclusions.\n\n");
    for rule in create_ignores::lines()
        .iter()
        .map(String::as_str)
        .chain(rules(&pre_staging_copy()))
    {
        if !policy.lines().any(|line| line == rule) {
            policy.push_str(rule);
            policy.push('\n');
        }
    }
    policy
}
fn check_daemon(api: &okilum_sync::Syncthing, id: &str) -> Result<()> {
    let observed = api.ignores(id)?;
    ensure!(
        observed["error"].is_null() || observed["error"] == "",
        "Syncthing could not load the shared include: {}",
        observed["error"]
    );
    let lines = observed["ignore"]
        .as_array()
        .context("Ignore readback missing")?;
    ensure!(
        lines.first().is_some_and(|s| s == INCLUDE),
        "Syncthing include readback mismatch"
    );
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn issue3764_receiver_copy_of_the_policy_gains_the_include() -> Result<()> {
        let policy = default_text(Some(b"/private-a\n*.tmp\n"))?;
        let standard = format!("{}\n", create_ignores::lines().join("\n"));
        assert!(upgradable(
            standard.as_bytes(),
            standard.as_bytes(),
            policy.as_bytes()
        ));
        // The receiver recorded the source's policy rules as its own bytes.
        let copy = format!("{}\n", rules(&policy).join("\n"));
        assert!(upgradable(
            copy.as_bytes(),
            copy.as_bytes(),
            policy.as_bytes()
        ));
        // Bytes Okilum did not record, local-only rules and CRLF stay for review.
        assert!(!upgradable(
            copy.as_bytes(),
            standard.as_bytes(),
            policy.as_bytes()
        ));
        let custom = format!("{copy}/local-only\n");
        assert!(!upgradable(
            custom.as_bytes(),
            custom.as_bytes(),
            policy.as_bytes()
        ));
        let crlf = copy.replace('\n', "\r\n");
        assert!(!upgradable(
            crlf.as_bytes(),
            crlf.as_bytes(),
            policy.as_bytes()
        ));
        // A copy recorded before the staging rule existed: the policy's own
        // standard exclusions arrive with the include.
        assert!(upgradable(
            b"/private-a\n",
            b"/private-a\n",
            policy.as_bytes()
        ));
        let mut partial: Vec<_> = rules(&policy)
            .into_iter()
            .filter(|rule| *rule != create_ignores::STAGING)
            .collect();
        partial.push("/private-a");
        let partial = format!("{}\n", partial.join("\n"));
        assert!(
            !upgradable(b"/private-a\n", b"/private-a\n", partial.as_bytes()),
            "a policy without the standard exclusions never gains the include"
        );
        Ok(())
    }
    /// #3764: the exact shape of a received vault's local file: the source's
    /// device-local block (comments, blank lines, no include) recorded before
    /// the staging rule, next to a shared policy that has it.
    #[test]
    fn issue3764_pre_staging_received_copy_gains_the_shared_include() -> Result<()> {
        let local = pre_staging_copy();
        assert!(!local
            .lines()
            .any(|line| line == create_ignores::STAGING || line == "/worktrees"));
        assert_eq!(local.lines().count(), 29);
        let policy = shared_policy();
        validate(&policy)?;
        assert!(upgradable(
            local.as_bytes(),
            local.as_bytes(),
            policy.as_bytes()
        ));
        let after = String::from_utf8(proposed(Some(local.as_bytes()))?)?;
        assert!(after.starts_with(INCLUDE) && after.ends_with(&local));
        // The exact recorded bytes only: one more local rule stays for review.
        let custom = format!("{local}/local-only\n");
        assert!(!upgradable(
            custom.as_bytes(),
            custom.as_bytes(),
            policy.as_bytes()
        ));
        Ok(())
    }
    #[test]
    fn shared_policy_preserves_local_bytes_and_rejects_self_exclusion() -> Result<()> {
        let local = b"// exact local CRLF\r\n/Life/private\r\n";
        let text = default_text(Some(local))?;
        validate(&text)?;
        let after = proposed(Some(local))?;
        assert!(after.ends_with(local));
        assert_eq!(proposed(Some(&after))?, after);
        for rule in [
            "*",
            "**",
            ".okilum",
            "/.okilum/**",
            "**/sync-ignore",
            "!private",
            "#include ../outside",
            "(?i).OKILUM",
        ] {
            assert!(validate(&format!("{text}\n{rule}\n")).is_err(), "{rule}");
        }
        Ok(())
    }
    #[test]
    fn shared_policy_files_refuse_symlinks_and_stale_revisions() -> Result<()> {
        use std::os::unix::fs::{symlink, MetadataExt};
        let root = tempfile::tempdir()?;
        let metadata = std::fs::metadata(root.path())?;
        let files = Files::open(root.path(), (metadata.dev(), metadata.ino()))?;
        let text = default_text(None)?;
        files.publish_policy(None, text.as_bytes())?;
        assert!(files.publish_policy(None, b"stale").is_err());
        files.publish_local(None, b"// current\r\n")?;
        assert!(files.publish_local(Some(b"stale"), b"replacement").is_err());
        let outside = root.path().join("outside");
        std::fs::write(&outside, b"untouched")?;
        std::fs::remove_file(root.path().join(".stignore"))?;
        symlink(&outside, root.path().join(".stignore"))?;
        assert!(files.publish_local(None, b"no").is_err());
        assert_eq!(std::fs::read(outside)?, b"untouched");
        Ok(())
    }
}

#[cfg(test)]
mod at_template_tests {
    use super::*;

    #[test]
    fn windows_issue2847_only_at_schema_supplies_shared_ignore_template() -> Result<()> {
        let root = tempfile::tempdir()?;
        let held = existing::VaultRoot::open(root.path())?;
        let files = Files::open(root.path(), held.identity()?)?;
        assert!(files.template()?.is_none());
        std::fs::create_dir(root.path().join("_Schema"))?;
        std::fs::write(root.path().join("_Schema/stignore.template"), b"legacy\r\n")?;
        let error = files.template().unwrap_err().to_string();
        assert!(error.contains("Move _Schema/stignore.template to @Schema/stignore.template"));
        assert!(files.policy()?.is_none());
        assert!(files.local()?.is_none());
        std::fs::create_dir(root.path().join("@Schema"))?;
        let error = files.template().unwrap_err().to_string();
        assert!(error.contains("Move _Schema/stignore.template to @Schema/stignore.template"));
        assert!(files.policy()?.is_none());
        assert!(files.local()?.is_none());
        std::fs::write(root.path().join("@Schema/stignore.template"), b"current\n")?;
        assert_eq!(files.template()?.as_deref(), Some(b"current\n".as_slice()));
        std::fs::write(root.path().join("@Schema/stignore.template"), b"")?;
        assert_eq!(
            files.template()?.as_deref(),
            Some(b"".as_slice()),
            "an intentionally empty @ template wins"
        );
        files.publish_policy(None, b"// saved policy\n/private\n")?;
        files.publish_local(None, b"// exact local\r\n/local\r\n")?;
        std::fs::remove_file(root.path().join("@Schema/stignore.template"))?;
        assert!(files.template().is_err(), "new defaults require migration");
        assert_eq!(
            files.policy()?.as_deref(),
            Some(b"// saved policy\n/private\n".as_slice())
        );
        assert_eq!(
            files.local()?.as_deref(),
            Some(b"// exact local\r\n/local\r\n".as_slice())
        );
        assert_eq!(
            std::fs::read(root.path().join("_Schema/stignore.template"))?,
            b"legacy\r\n"
        );
        Ok(())
    }
}
