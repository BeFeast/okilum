//! Vault sidebar state: the folder tree's collapse and hidden-file settings,
//! plus the Recent and Pinned stores the title bar reads (#1508). The sidebar
//! offers Tree and Now. The application section
//! consumes the Inbox inventory projection.
use anyhow::{Context, Result};
use okilum_core::Vault;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};

/// How many notes the title-bar Recent menu lists before «Show all» (#1517).
pub const RECENT_SHOWN: usize = 6;
/// Kept vault-wide. Inside a project the Recent menu filters this list to the
/// project's folder (#1517), so it keeps more than one menu shows.
pub const RECENT_KEPT: usize = 40;

/// Notes created within this window and not yet filed are the Inbox.
pub const INBOX_WINDOW_SECS: u64 = 14 * 24 * 60 * 60;
/// `first_seen` marker for notes that existed when the baseline was taken.
const PRESENT_AT_BASELINE: u64 = 0;

/// The newest `all_files_at` read or issued by this process. Its windows share
/// it, so a later choice gets a later stamp even when the clock moves back.
static NEWEST_ALL_FILES_AT: Mutex<u64> = Mutex::new(0);

fn newest_all_files_at() -> MutexGuard<'static, u64> {
    NEWEST_ALL_FILES_AT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Saves of one file run one at a time in this process, and a number decides
/// whether one is still written:
/// - A save gets its number when it is asked for, never later. Retries, the
///   final save and a recovery keep the number of the request they serve.
/// - A number is stored here only once its save is in the file. An ordinary
///   save, which writes a whole state, is dropped if a higher one is stored. A
///   recovery adds to what is there, so it is never dropped.
/// - [`recovery::Saves`] holds the numbers of one load of one file. Numbers of
///   different files do not compare, so every load starts with a new one.
#[derive(Default)]
struct Saving {
    lock: Mutex<()>,
    /// The number given to the last save any window asked for.
    asked: AtomicU64,
    /// The newest of those numbers that has reached the file.
    saved: AtomicU64,
}

impl Saving {
    fn ask(&self) -> u64 {
        self.asked.fetch_add(1, SeqCst) + 1
    }

    /// A save asked for later is in the file: this one would undo it.
    fn superseded(&self, sequence: u64) -> bool {
        self.saved.load(SeqCst) > sequence
    }

    fn saved(&self, sequence: u64) {
        self.saved.fetch_max(sequence, SeqCst);
    }
}

fn saving(path: &Path) -> Arc<Saving> {
    static FILES: Mutex<BTreeMap<PathBuf, Arc<Saving>>> = Mutex::new(BTreeMap::new());
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.entry(path.to_owned()).or_default().clone()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Section {
    /// Labels Recent entries; no longer a sidebar section (#1508).
    Recent,
    /// Labels Pinned entries; no longer a sidebar section (#1508).
    Pinned,
    /// Decode legacy profile/layout values; never rendered as sidebar sections.
    Inbox,
    /// Decode legacy profile/layout values; never rendered as sidebar sections.
    Projects,
    Folders,
    /// The Properties section of the right panel (#386); kept here so its
    /// collapsed state persists with the other sections.
    Properties,
}

/// The only section the left sidebar renders (#1508): the folder tree.
pub const LEFT_SECTIONS: [Section; 1] = [Section::Folders];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LeftMode {
    Now,
    /// The retired Areas tab (#3723) reopens as the tree.
    #[default]
    #[serde(alias = "areas")]
    Tree,
}

impl LeftMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Now => "Now",
            Self::Tree => "Tree",
        }
    }

    pub fn sidebar_tab(self) -> Option<Self> {
        match self {
            Self::Now => None,
            tab => Some(tab),
        }
    }
}

impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Section::Recent => "Recent",
            Section::Pinned => "Pinned",
            Section::Inbox => "Inbox",
            Section::Projects => "Projects",
            Section::Folders => "Folders",
            Section::Properties => "Properties",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The visible mode can change temporarily during navigation.
    #[serde(skip)]
    pub left_mode: LeftMode,
    #[serde(default, rename = "left_mode", skip_serializing_if = "Option::is_none")]
    saved_left_mode: Option<LeftMode>,
    /// Now is opt-in. Explicit choices are persisted per vault.
    #[serde(default)]
    pub now_enabled: Option<bool>,
    #[serde(default)]
    pub now_offer_answered: bool,
    /// The contextual Agents offer was answered for this vault folder.
    #[serde(default)]
    pub agents_offer_answered: bool,
    /// The contextual Logs offer was answered for this vault folder.
    #[serde(default)]
    pub logs_offer_answered: bool,
    /// The contextual Sync offer was answered for this vault folder.
    #[serde(default)]
    pub sync_offer_answered: bool,
    /// «All files» was chosen: the file tree replaces the areas.
    #[serde(default)]
    all_files: bool,
    /// When that was chosen, in unix milliseconds, or just after the newest
    /// known choice if the clock is behind it: several windows of a vault save
    /// this state, and the newest choice wins.
    #[serde(default)]
    all_files_at: u64,
    /// The tree shows only until the window closes: a folder was revealed.
    #[serde(skip)]
    pub files_revealed: bool,
    /// The one area open in the sidebar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_area: Option<String>,
    /// Every topic of the open area is listed.
    #[serde(skip)]
    pub all_topics: bool,
    /// The note whose area was opened last, so that it opens only once.
    #[serde(skip)]
    pub area_followed: String,
    /// Last published areas: they show in the first frame, before the index.
    #[serde(default, with = "shared", skip_serializing_if = "Option::is_none")]
    pub areas: Option<Arc<okilum_core::records::areas::Areas>>,
    #[serde(default)]
    pub now_collapsed: BTreeSet<String>,
    #[serde(default)]
    pub now_expanded: BTreeSet<String>,
    /// Most recent first: (root-relative note, unix seconds).
    #[serde(default)]
    pub recent: Vec<(String, u64)>,
    /// Notes or folders, in pin order.
    #[serde(default)]
    pub pinned: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub path_identities: BTreeMap<String, identity::Identity>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub moved_uncertain: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_shortcuts: Option<cutover::ArchiveShortcuts>,
    /// Only `Folders` is written. Older profiles may still carry Recent or
    /// Pinned here; they are read and ignored. The retired `scroll_revealed`
    /// and `folders_only_restore` keys are dropped on load (#1508).
    #[serde(default, serialize_with = "write_collapsed")]
    pub collapsed: BTreeSet<Section>,
    /// Kept outside `collapsed` so an older build, which cannot read the
    /// `Properties` variant, does not discard the whole state.
    #[serde(default)]
    pub properties_collapsed: bool,
    #[serde(default)]
    pub open_drafts_collapsed: bool,
    /// Show `_`/`.` files and folders in the tree for this root (#395).
    #[serde(default)]
    pub show_hidden: bool,
    /// Fallback creation time for files whose platform reports no birth time:
    /// the first time this app saw them. Paths present when the baseline was
    /// taken are treated as old and never recorded.
    #[serde(default)]
    pub first_seen: BTreeMap<String, u64>,
    #[serde(default)]
    pub baseline_taken: bool,
    /// «Don't ask for this vault»: no offer to add Okilum's lines to `.stignore` (#1248).
    #[serde(default)]
    pub stignore_declined: bool,
    /// Projects entered successfully, most recent first, vault-relative (#1520).
    #[serde(default)]
    pub recent_projects: Vec<String>,
    /// Recent selections by T3 project id, scoped to this vault.
    #[serde(default)]
    pub recent_t3_projects: Vec<String>,
    /// Project folders whose Recent/Pinned menus show the whole vault. A
    /// project not listed here shows its own notes, the default (#1517).
    #[serde(default)]
    pub nav_all_vault: BTreeSet<String>,
    /// Set while the saved state exists but has not been read (#4245).
    #[serde(skip)]
    unread: Option<Box<recovery::Session>>,
}

/// Shared with the published index: saving clones the state on the UI thread.
mod shared {
    use super::Arc;
    use okilum_core::records::areas::Areas;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(
        areas: &Option<Arc<Areas>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        areas.as_deref().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Arc<Areas>>, D::Error> {
        Ok(Option::<Areas>::deserialize(deserializer)?.map(Arc::new))
    }
}

pub mod cutover;
pub mod identity;
pub mod inbox;
pub mod moves;
pub mod recovery;
pub mod tree_chrome;
pub mod tree_model;

fn write_collapsed<S: serde::Serializer>(
    sections: &BTreeSet<Section>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    sections
        .iter()
        .filter(|s| LEFT_SECTIONS.contains(s))
        .collect::<Vec<_>>()
        .serialize(serializer)
}

impl State {
    pub fn path(directory: &Path, root: &Path) -> PathBuf {
        let digest = Sha256::digest(root.to_string_lossy().as_bytes());
        let key: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
        directory.join("sidebar").join(format!("{key}.json"))
    }

    /// The saved state, or an empty one. After a read error that one is
    /// [unread](Self::is_unread) and cannot replace the file.
    pub fn load(path: &Path) -> Self {
        match Self::read(path) {
            Ok(saved) => saved.unwrap_or_default(),
            Err(error) => {
                diagnostic_error!("Cannot read the sidebar state: {error}");
                Self::unread()
            }
        }
    }

    /// A missing file is an empty state; `None` is one with contents this
    /// build cannot use.
    fn read(path: &Path) -> std::io::Result<Option<Self>> {
        Ok(match recovery::contents(path)? {
            Some(bytes) => Self::parse(&bytes),
            None => Some(Self::default()),
        })
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let legacy_choice = value.get("left_mode").is_some() && value.get("now_enabled").is_none();
        let mut state: Self = serde_json::from_value(value).ok()?;
        state.left_mode = state.saved_left_mode.unwrap_or_default();
        // Existing persisted mode choices must survive this upgrade.
        if legacy_choice {
            state.now_enabled = Some(true);
        }
        let mut newest = newest_all_files_at();
        *newest = state.all_files_at.max(*newest);
        Some(state)
    }

    pub fn now_enabled(&self) -> bool {
        self.now_enabled == Some(true)
    }

    /// Apply an explicit mode choice.
    /// Return whether the visible mode or the saved preference changed.
    pub fn select_left_mode(&mut self, mode: LeftMode) -> bool {
        let visible_changed = self.left_mode != mode;
        let saved_changed = self.saved_left_mode != Some(mode);
        self.left_mode = mode;
        if saved_changed {
            self.saved_left_mode = Some(mode);
        }
        visible_changed || saved_changed
    }

    pub fn saved_tab(&self) -> Option<LeftMode> {
        self.saved_left_mode.and_then(LeftMode::sidebar_tab)
    }

    pub fn tab_to_save(&self) -> Option<LeftMode> {
        self.saved_tab()
            .or(self.legacy_now().then_some(LeftMode::Tree))
    }

    pub fn all_files(&self) -> bool {
        self.all_files
    }

    pub fn choose_all_files(&mut self, all_files: bool) {
        self.all_files = all_files;
        self.files_revealed = false;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_millis() as u64);
        let mut newest = newest_all_files_at();
        *newest = now.max(newest.saturating_add(1));
        self.all_files_at = *newest;
    }

    pub fn legacy_now(&self) -> bool {
        self.saved_left_mode == Some(LeftMode::Now) && self.now_enabled()
    }

    pub fn initialize_now(&mut self) -> bool {
        // An unread state may hold the choice.
        if self.now_enabled.is_some() || self.is_unread() {
            return false;
        }
        self.now_enabled = Some(false);
        self.now_collapsed
            .extend(["changes", "pins"].map(str::to_owned));
        true
    }

    pub fn set_now_enabled(&mut self, enabled: bool) {
        self.now_offer_answered = true;
        self.now_enabled = Some(enabled);
    }

    /// Constructs a legacy sidebar choice for compatibility tests.
    pub fn choose_now(&mut self, enabled: bool) {
        self.set_now_enabled(enabled);
        self.select_left_mode(if enabled {
            LeftMode::Now
        } else {
            LeftMode::Tree
        });
    }

    pub fn offer_now(&self, relevant: bool) -> bool {
        relevant && !self.now_enabled() && !self.now_offer_answered
    }

    /// Save from a background task. Saves are serialized and a snapshot older
    /// than the latest requested one is dropped, so disk never goes backwards.
    pub fn save_ordered(&self, path: &Path, sequence: u64, saves: &recovery::Saves) -> Result<()> {
        let file = saving(path);
        let _guard = file.lock.lock().unwrap_or_else(|error| error.into_inner());
        if !saves.is_latest(sequence) {
            return Ok(());
        }
        if !file.superseded(sequence) {
            self.save(path)?;
            file.saved(sequence);
        }
        saves.saved(sequence);
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        anyhow::ensure!(
            !self.is_unread(),
            "The saved sidebar state has not been read yet and is kept"
        );
        // A stale sidebar snapshot from another window cannot undo an opt-out.
        let mut next = self.clone();
        // Contents that cannot be read may be ones this build must set aside.
        let previous = match Self::read(path).context("The saved sidebar state is kept")? {
            Some(previous) => previous,
            None => {
                recovery::set_aside(path)?;
                Self::default()
            }
        };
        next.agents_offer_answered |= previous.agents_offer_answered;
        next.logs_offer_answered |= previous.logs_offer_answered;
        next.sync_offer_answered |= previous.sync_offer_answered;
        if previous.all_files_at > next.all_files_at {
            next.all_files = previous.all_files;
            next.all_files_at = previous.all_files_at;
        }
        next.replace(path)
    }

    fn replace(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("sidebar state has no directory")?;
        std::fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(".sidebar-{}.json", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec(self)?;
        crate::storage_failure::replace_file("sidebar", &temporary, path, &bytes)?;
        Ok(())
    }

    /// Reopening (or reloading) the most recent note is not a new visit.
    pub fn record_open(&mut self, rel: &str, now: u64) -> bool {
        if self.recent.first().is_some_and(|(path, _)| path == rel) {
            return false;
        }
        self.recent.retain(|(path, _)| path != rel);
        self.recent.insert(0, (rel.to_owned(), now));
        self.recent.truncate(RECENT_KEPT);
        true
    }

    pub fn is_pinned(&self, path: &str) -> bool {
        self.pinned.iter().any(|p| p == path)
    }

    pub fn toggle_pin(&mut self, path: &str) {
        if self.is_pinned(path) {
            self.pinned.retain(|p| p != path);
        } else {
            self.pinned.push(path.to_owned());
        }
        self.note_pin(path, self.is_pinned(path));
    }

    pub fn is_collapsed(&self, section: Section) -> bool {
        match section {
            Section::Properties => self.properties_collapsed,
            other => self.collapsed.contains(&other),
        }
    }

    pub fn toggle_section(&mut self, section: Section) {
        self.chose(recovery::Choice::Section, section.label());
        if section == Section::Properties {
            self.properties_collapsed = !self.properties_collapsed;
            return;
        }
        if !self.collapsed.remove(&section) {
            self.collapsed.insert(section);
        }
    }

    /// Drop recents and first sightings whose files no longer exist in the
    /// inventory. Pins stay: a pin the user made is never dropped silently.
    /// A pinned file moved or deleted outside Okilum shows as missing in the
    /// pinned row until the user removes it (#2789); the Pinned menu leaves
    /// it out, as before.
    pub fn prune(&mut self, vault: &Vault) {
        let entries: std::collections::HashSet<&str> =
            vault.entries.iter().map(|e| e.path.as_str()).collect();
        let known = |path: &str| entries.contains(path);
        if vault.inventory_complete {
            self.recent.retain(|(path, _)| known(path));
            self.first_seen.retain(|path, _| known(path));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboxReason {
    VaultRoot,
    DomainRoot,
    NoIncomingLinks,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxItem {
    pub path: String,
    pub created: u64,
    pub reason: InboxReason,
    /// The top-level folder for `DomainRoot`.
    pub domain: Option<String>,
    identity: Option<identity::Identity>,
}

/// Recently created notes not yet built into the structure: created within
/// the window, and either directly in the vault or a domain root (not inside
/// Projects/Areas/Resources/Archive), or without incoming links. Items leave
/// on their own once moved into a deeper folder and linked.
///
/// `created_at` supplies the platform birth time; `None` falls back to
/// `first_seen`, which this call extends for newly appeared notes.
pub fn compute_inbox(
    vault: &Vault,
    first_seen: &mut BTreeMap<String, u64>,
    baseline_taken: bool,
    now: u64,
    created_at: impl Fn(&str) -> Option<u64>,
) -> Vec<InboxItem> {
    let mut items = Vec::new();
    for note in &vault.notes {
        // Service folders are excluded by inventory; tree visibility is unrelated.
        if okilum_core::projects::archived(&note.path) {
            continue;
        }
        let created = match created_at(&note.path) {
            Some(created) => created,
            // Notes present when the baseline is taken are old: record them
            // with the epoch so a later pass does not date them "now".
            None if !baseline_taken => {
                first_seen
                    .entry(note.path.clone())
                    .or_insert(PRESENT_AT_BASELINE);
                continue;
            }
            None => match *first_seen.entry(note.path.clone()).or_insert(now) {
                PRESENT_AT_BASELINE => continue,
                seen => seen,
            },
        };
        if now.saturating_sub(created) > INBOX_WINDOW_SECS {
            continue;
        }
        let segments: Vec<&str> = note.path.split('/').collect();
        let reason = match segments.len() {
            1 => Some(InboxReason::VaultRoot),
            2 => Some(InboxReason::DomainRoot),
            _ if vault.backlinks(&note.path).is_empty() => Some(InboxReason::NoIncomingLinks),
            _ => None,
        };
        if let Some(reason) = reason {
            items.push(InboxItem {
                domain: (reason == InboxReason::DomainRoot).then(|| segments[0].to_owned()),
                path: note.path.clone(),
                created,
                reason,
                identity: None,
            });
        }
    }
    items.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.path.cmp(&b.path)));
    items
}

/// Platform birth time of a file, in unix seconds.
pub fn birth_time(root: &Path, rel: &str) -> Option<u64> {
    std::fs::symlink_metadata(root.join(rel))
        .and_then(|m| m.created())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

pub use crate::clock::now;

/// Compact relative age: "now", "12m", "3h", "yesterday", "4d", "3w".
/// Used by the title-bar Recent menu (#1517).
pub fn age_label(then: u64, now: u64) -> String {
    let secs = now.saturating_sub(then);
    match secs {
        0..60 => "now".into(),
        60..3_600 => format!("{}m", secs / 60),
        3_600..86_400 => format!("{}h", secs / 3_600),
        86_400..172_800 => "yesterday".into(),
        172_800..1_209_600 => format!("{}d", secs / 86_400),
        _ => format!("{}w", secs / 604_800),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_all_files_choice_wins_over_another_window() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sidebar.json");
        let mut first = State {
            areas: Some(Arc::default()),
            ..State::default()
        };
        let mut second = first.clone();
        first.choose_all_files(true);
        first.save(&path).unwrap();
        second.record_open("Other.md", 5);
        second.save(&path).unwrap();
        let saved = State::load(&path);
        assert!(saved.all_files(), "a stale window kept the choice");
        assert_eq!(saved.recent.len(), 1);
        assert_eq!(saved.areas, second.areas);

        std::thread::sleep(std::time::Duration::from_millis(2));
        second.choose_all_files(false);
        second.save(&path).unwrap();
        first.save(&path).unwrap();
        assert!(!State::load(&path).all_files());
    }

    #[test]
    fn a_later_all_files_choice_wins_after_the_clock_moves_back() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sidebar.json");
        // The other window opened before the first one chose, and that choice
        // was made while the clock was ahead (2100-01-01).
        let mut second = State::default();
        std::fs::write(&path, r#"{"all_files":true,"all_files_at":4102444800000}"#).unwrap();
        let mut first = State::load(&path);
        assert!(first.all_files());

        second.choose_all_files(false);
        second.save(&path).unwrap();
        assert!(!State::load(&path).all_files(), "the later Areas choice");
        first.save(&path).unwrap();
        assert!(!State::load(&path).all_files(), "a stale window saved");

        first.choose_all_files(true);
        first.save(&path).unwrap();
        second.save(&path).unwrap();
        assert!(State::load(&path).all_files(), "the later All files choice");
    }

    #[test]
    fn a_saved_areas_tab_reopens_as_the_tree_and_keeps_the_profile() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("areas.json");
        std::fs::write(
            &path,
            r#"{"left_mode":"areas","now_enabled":false,"areas_expanded":["health"],"pinned":["a.md"]}"#,
        )
        .unwrap();
        let state = State::load(&path);
        assert_eq!(state.left_mode, LeftMode::Tree);
        assert_eq!(state.saved_tab(), Some(LeftMode::Tree));
        assert_eq!(state.pinned, ["a.md"], "the rest of the profile survives");
        state.save(&path).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains(r#""left_mode":"tree""#), "{written}");
        assert!(!written.contains("areas"), "{written}");
    }

    #[test]
    fn offer_dismissals_survive_a_stale_window_save_and_are_folder_scoped() {
        let directory = tempfile::tempdir().unwrap();
        let path = State::path(directory.path(), Path::new("/checkout"));
        let stale = State::default();
        let mut declined = stale.clone();
        declined.agents_offer_answered = true;
        declined.logs_offer_answered = true;
        declined.sync_offer_answered = true;
        declined.save(&path).unwrap();
        stale.save(&path).unwrap();
        let saved = State::load(&path);
        assert!(saved.agents_offer_answered);
        assert!(saved.logs_offer_answered);
        assert!(saved.sync_offer_answered);
        let other = State::load(&State::path(directory.path(), Path::new("/notes")));
        assert!(!other.agents_offer_answered);
        assert!(!other.logs_offer_answered);
        assert!(!other.sync_offer_answered);
    }

    #[test]
    fn second_brain_offer_is_contextual_and_answers_persist_per_vault() {
        let directory = tempfile::tempdir().unwrap();
        let path = State::path(directory.path(), Path::new("/linked-vault"));
        let mut state = State::default();
        state.initialize_now();
        assert!(!state.offer_now(false));
        assert!(state.offer_now(true));
        state.now_offer_answered = true;
        state.save(&path).unwrap();
        let mut reopened = State::load(&path);
        assert!(!reopened.offer_now(true));
        assert!(!reopened.now_enabled());
        assert_eq!(reopened.left_mode, LeftMode::Tree);
        reopened.choose_now(true);
        reopened.save(&path).unwrap();
        let enabled = State::load(&path);
        assert!(enabled.now_enabled());
        assert_eq!(enabled.left_mode, LeftMode::Now);
        assert!(!enabled.offer_now(true));
        assert!(
            State::load(&State::path(directory.path(), Path::new("/another-vault")))
                .offer_now(true)
        );
    }

    #[test]
    fn tree_is_the_default_for_every_vault_and_manual_choices_survive_reopen() {
        let directory = tempfile::tempdir().unwrap();
        for has_projects in [false, true] {
            let root = directory
                .path()
                .join(if has_projects { "projects" } else { "notes" });
            let path = State::path(directory.path(), &root);
            let mut state = State::load(&path);
            assert!(state.initialize_now());
            assert!(!state.now_enabled());
            assert_eq!(state.left_mode, LeftMode::Tree);
            state.save(&path).unwrap();
            let mut reopened = State::load(&path);
            assert!(
                !reopened.initialize_now(),
                "discovery cannot reset a stored decision"
            );
            assert_eq!(reopened, state);
            reopened.choose_now(true);
            reopened.select_left_mode(LeftMode::Tree);
            reopened.save(&path).unwrap();
            let mut manual = State::load(&path);
            assert!(!manual.initialize_now());
            assert!(
                manual.now_enabled(),
                "manual enable wins in a plain note vault"
            );
            assert_eq!(
                manual.left_mode,
                LeftMode::Tree,
                "manual Tree selection is retained"
            );
            manual.choose_now(false);
            manual.save(&path).unwrap();
            let mut disabled = State::load(&path);
            assert!(!disabled.initialize_now());
            assert!(
                !disabled.now_enabled(),
                "manual disable wins even after discovering projects"
            );
            assert_eq!(disabled.left_mode, LeftMode::Tree);
        }
    }

    #[test]
    fn legacy_persisted_mode_selection_is_not_overwritten_by_migration() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy.json");
        for (mode, expected) in [
            ("tree", LeftMode::Tree),
            ("now", LeftMode::Now),
            ("areas", LeftMode::Tree),
        ] {
            std::fs::write(&path, format!("{{\"left_mode\":\"{mode}\"}}")).unwrap();
            let mut state = State::load(&path);
            assert!(!state.initialize_now());
            assert!(state.now_enabled());
            assert_eq!(state.left_mode, expected);
            assert_eq!(state.legacy_now(), mode == "now");
            assert_eq!(state.tab_to_save(), Some(LeftMode::Tree));
        }
    }

    const DAY: u64 = 86_400;

    #[test]
    fn tree_mode_is_only_the_tree_and_its_toggle_spares_the_right_panel() {
        assert_eq!(LEFT_SECTIONS, [Section::Folders]);
        let mut state = State {
            properties_collapsed: true,
            ..Default::default()
        };
        state.toggle_section(Section::Folders);
        assert!(state.is_collapsed(Section::Folders));
        assert!(
            state.properties_collapsed,
            "the right panel keeps its own state"
        );
        state.toggle_section(Section::Folders);
        assert!(!state.is_collapsed(Section::Folders));
        state.toggle_section(Section::Properties);
        assert!(!state.properties_collapsed);
        assert!(!state.is_collapsed(Section::Folders));
    }

    fn vault_with(notes: &[(&str, &str)]) -> Vault {
        let root = std::env::temp_dir().join(format!("okilum-inbox-{}", uuid::Uuid::new_v4()));
        for (path, body) in notes {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, body).unwrap();
        }
        let vault = Vault::scan(&root).unwrap();
        let _ = std::fs::remove_dir_all(root);
        vault
    }

    #[test]
    fn inbox_is_new_and_unfiled_and_leaves_on_its_own() {
        let vault = vault_with(&[
            ("Loose.md", "# Loose"),
            ("Work/Idea.md", "# Idea"),
            ("Work/Projects/Linked.md", "# Linked"),
            ("Work/Projects/Orphan.md", "# Orphan"),
            ("Work/Projects/Old.md", "# Old"),
            ("Work/Areas/Index.md", "See [[Linked]]."),
            ("_Assets/Template.md", "# Template"),
            ("Work/4 Archive/Done.md", "# Done"),
        ]);
        let now = 100 * DAY;
        let created = |path: &str| match path {
            "Work/Projects/Old.md" => Some(now - 30 * DAY),
            "Work/Areas/Index.md" => Some(now - 60 * DAY),
            _ => Some(now - DAY),
        };
        let mut seen = BTreeMap::new();
        let items = compute_inbox(&vault, &mut seen, true, now, created);
        let found: Vec<(&str, InboxReason)> =
            items.iter().map(|i| (i.path.as_str(), i.reason)).collect();
        assert!(found.contains(&("Loose.md", InboxReason::VaultRoot)));
        assert!(found.contains(&("Work/Idea.md", InboxReason::DomainRoot)));
        assert!(found.contains(&("Work/Projects/Orphan.md", InboxReason::NoIncomingLinks)));
        // Filed and linked or too old: not Inbox. Hidden ordinary notes still qualify.
        assert!(!found.iter().any(|(p, _)| *p == "Work/Projects/Linked.md"));
        assert!(!found.iter().any(|(p, _)| *p == "Work/Projects/Old.md"));
        assert!(found.contains(&("_Assets/Template.md", InboxReason::DomainRoot)));
        assert!(!found.iter().any(|(p, _)| p.contains("Archive")));
        assert_eq!(
            items.len(),
            4,
            "positive control: all four new unfiled notes, including _Assets"
        );
        assert_eq!(
            items
                .iter()
                .find(|i| i.path == "Work/Idea.md")
                .unwrap()
                .domain
                .as_deref(),
            Some("Work")
        );
    }

    #[test]
    fn first_seen_fallback_starts_after_the_baseline() {
        let before = vault_with(&[("Loose.md", "# Loose")]);
        let mut seen = BTreeMap::new();
        // No birth time and no baseline yet: existing notes count as old and
        // stay old on later passes (no flood after the baseline).
        assert!(compute_inbox(&before, &mut seen, false, 10 * DAY, |_| None).is_empty());
        assert_eq!(seen.get("Loose.md"), Some(&PRESENT_AT_BASELINE));
        assert!(compute_inbox(&before, &mut seen, true, 11 * DAY, |_| None).is_empty());
        // A note that appears after the baseline is dated by first sight.
        let after = vault_with(&[("Loose.md", "# Loose"), ("New.md", "# New")]);
        let items = compute_inbox(&after, &mut seen, true, 12 * DAY, |_| None);
        assert_eq!(
            items.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(),
            ["New.md"],
            "positive control: only the post-baseline note"
        );
        assert_eq!(seen.get("New.md"), Some(&(12 * DAY)));
        assert!(compute_inbox(&after, &mut seen, true, 30 * DAY, |_| None).is_empty());
    }

    /// #1508: profiles written while Recent and Pinned were sidebar sections
    /// still load. Their pins and recents survive; the retired section state
    /// (Recent/Pinned collapse, scroll reveals, Folders-only snapshots of any
    /// shape) is read, ignored and not written back.
    #[test]
    fn older_profiles_keep_pins_and_recent_and_drop_retired_section_state() {
        for restore in [
            "[true,false,true,true,false]",
            "[true,false,true]",
            "[true]",
        ] {
            let state: State = serde_json::from_str(&format!(
                r#"{{"recent":[["a.md",7]],"pinned":["keep.md"],
                    "collapsed":["recent","pinned","inbox","folders"],
                    "scroll_revealed":["recent","pinned"],
                    "folders_only_restore":{restore},
                    "properties_collapsed":true,"show_hidden":true}}"#
            ))
            .unwrap_or_else(|e| panic!("{restore}: {e}"));
            assert_eq!(state.pinned, ["keep.md"], "{restore}");
            assert_eq!(state.recent, [("a.md".to_owned(), 7)], "{restore}");
            assert!(state.is_collapsed(Section::Folders));
            assert!(state.properties_collapsed && state.show_hidden);
            let written: serde_json::Value =
                serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
            assert_eq!(written["collapsed"], serde_json::json!(["folders"]));
            assert!(written.get("scroll_revealed").is_none());
            assert!(written.get("folders_only_restore").is_none());
            assert_eq!(written["pinned"], serde_json::json!(["keep.md"]));
        }
    }

    /// #2789: pruning a complete inventory drops a vanished recent but keeps
    /// the vanished pin, so the pinned row can show it as missing.
    #[test]
    fn prune_keeps_missing_pins_and_drops_missing_recents() {
        let mut vault = Vault::from_note_paths(["kept.md".to_string()]);
        vault.inventory_complete = true;
        let mut state = State::default();
        state.record_open("gone.md", 1);
        state.record_open("kept.md", 2);
        state.toggle_pin("gone.md");
        state.toggle_pin("kept.md");
        state.prune(&vault);
        assert_eq!(
            state.recent,
            [("kept.md".to_owned(), 2)],
            "control: prune ran"
        );
        assert_eq!(state.pinned, ["gone.md", "kept.md"]);
    }

    #[test]
    fn state_recent_pins_sections_round_trip_atomically() {
        let directory =
            std::env::temp_dir().join(format!("okilum-sidebar-{}", uuid::Uuid::new_v4()));
        let path = State::path(&directory, Path::new("/vault/a"));
        assert_ne!(path, State::path(&directory, Path::new("/vault/b")));
        let mut state = State::default();
        for i in 0..RECENT_KEPT as u64 + 2 {
            state.record_open(&format!("n{i}.md"), i);
        }
        state.record_open("n3.md", 99);
        assert_eq!(state.recent.len(), RECENT_KEPT);
        assert_eq!(state.recent[0], ("n3.md".to_owned(), 99));
        state.toggle_pin("Work/Projects");
        state.toggle_section(Section::Folders);
        state.save(&path).unwrap();
        assert_eq!(State::load(&path), state);
        state.toggle_pin("Work/Projects");
        assert!(!state.is_pinned("Work/Projects"));
        assert_eq!(age_label(0, 90), "1m");
        assert_eq!(age_label(0, DAY + 5), "yesterday");
        let _ = std::fs::remove_dir_all(directory);
    }
}
