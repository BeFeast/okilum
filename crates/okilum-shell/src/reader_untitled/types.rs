//! Scratch drafts of another type than Markdown (#3474).
//!
//! A draft's type is its document's extension: `Untitled.md` by default,
//! `Untitled.js`, `Untitled.json`, `Untitled.py` … otherwise. The extension
//! is what every viewer already reads, so highlighting, Format/Validate and
//! Save follow it without a separate setting. «New draft of type…» creates a
//! draft as a chosen type; «Change type…» renames the open draft's document
//! inside its own folder, keeping its text. The rename never replaces a file
//! and happens only after every editor has let go of the draft and its newest
//! text is on disk; any failure leaves the original draft as it was.
use super::*;
use anyhow::ensure;
use gpui_base::ElementExt as _;
use okilum_core::file_editor::{FileEditor, Save};

gpui::actions!(
    draft_type,
    [
        NewDraftOfType,
        ChangeDraftType,
        TypeAccept,
        TypeNext,
        TypePrevious,
        CloseTypePicker
    ]
);

pub(crate) const CHANGE_LABEL: &str = "Change type…";
pub(crate) const NEW_LABEL: &str = "New draft of type…";
#[cfg(any(windows, test))]
pub(crate) const NEW_OF_TYPE_KEY_WINDOWS: &str = "alt-t";
#[cfg(target_os = "macos")]
pub(crate) const NEW_OF_TYPE_KEY: &str = "cmd-alt-shift-n";
/// Alt+Shift switches the input language on Windows, Ctrl+Shift+B/F are
/// taken by Microsoft Pinyin, Ctrl+Shift+N is New Window, and Ctrl+Alt is
/// AltGr: Alt+T pairs with Alt+N (New scratch) and is free on Windows.
#[cfg(windows)]
pub(crate) const NEW_OF_TYPE_KEY: &str = NEW_OF_TYPE_KEY_WINDOWS;
#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) const NEW_OF_TYPE_KEY: &str = "alt-shift-n";
/// Recently chosen types, newest first, one extension per line.
const RECENT: &str = "untitled-types";
const RECENT_KEPT: usize = 5;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(NEW_OF_TYPE_KEY, NewDraftOfType, None),
        KeyBinding::new("enter", TypeAccept, Some("DraftTypePicker > Input")),
        KeyBinding::new("down", TypeNext, Some("DraftTypePicker > Input")),
        KeyBinding::new("up", TypePrevious, Some("DraftTypePicker > Input")),
        KeyBinding::new("escape", CloseTypePicker, Some("DraftTypePicker > Input")),
    ]);
}

/// One type a draft can have.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DraftType {
    pub extension: &'static str,
    pub name: &'static str,
    /// Other words that find it: languages and their common extensions.
    pub aliases: &'static [&'static str],
}

impl DraftType {
    /// The draft document's file name for this type.
    pub fn file_name(&self) -> String {
        format!("{STEM}.{}", self.extension)
    }

    fn label(&self) -> String {
        format!("{} (.{})", self.name, self.extension)
    }

    /// Typing filters by extension, name or alias; a leading dot is allowed.
    fn matches(&self, query: &str) -> bool {
        let query = query.trim().trim_start_matches('.').to_lowercase();
        query.is_empty()
            || self.extension.starts_with(&query)
            || self.name.to_lowercase().contains(&query)
            || self.aliases.iter().any(|alias| alias.starts_with(&query))
    }
}

pub(crate) const MARKDOWN: DraftType = DraftType {
    extension: "md",
    name: "Markdown",
    aliases: &["markdown", "note"],
};

/// Every type offered, Markdown first. Each extension is one the code viewer
/// recognises (`reader_code_file::language`), so the draft is highlighted.
pub(crate) const TYPES: &[DraftType] = &[
    MARKDOWN,
    DraftType {
        extension: "txt",
        name: "Plain text",
        aliases: &["text", "plain"],
    },
    DraftType {
        extension: "js",
        name: "JavaScript",
        aliases: &["javascript", "node", "ecmascript"],
    },
    DraftType {
        extension: "ts",
        name: "TypeScript",
        aliases: &["typescript"],
    },
    DraftType {
        extension: "json",
        name: "JSON",
        aliases: &[],
    },
    DraftType {
        extension: "py",
        name: "Python",
        aliases: &["python"],
    },
    DraftType {
        extension: "sh",
        name: "Shell",
        aliases: &["bash", "shell", "zsh"],
    },
    DraftType {
        extension: "html",
        name: "HTML",
        aliases: &["htm"],
    },
    DraftType {
        extension: "css",
        name: "CSS",
        aliases: &[],
    },
    DraftType {
        extension: "yaml",
        name: "YAML",
        aliases: &["yml"],
    },
    DraftType {
        extension: "toml",
        name: "TOML",
        aliases: &[],
    },
    DraftType {
        extension: "xml",
        name: "XML",
        aliases: &[],
    },
    DraftType {
        extension: "sql",
        name: "SQL",
        aliases: &[],
    },
    DraftType {
        extension: "csv",
        name: "CSV",
        aliases: &[],
    },
    DraftType {
        extension: "rs",
        name: "Rust",
        aliases: &["rust"],
    },
    DraftType {
        extension: "go",
        name: "Go",
        aliases: &["golang"],
    },
    DraftType {
        extension: "java",
        name: "Java",
        aliases: &[],
    },
    DraftType {
        extension: "c",
        name: "C",
        aliases: &[],
    },
    DraftType {
        extension: "cpp",
        name: "C++",
        aliases: &["cplusplus", "cxx", "cc"],
    },
    DraftType {
        extension: "cs",
        name: "C#",
        aliases: &["csharp"],
    },
    DraftType {
        extension: "swift",
        name: "Swift",
        aliases: &[],
    },
    DraftType {
        extension: "kt",
        name: "Kotlin",
        aliases: &["kotlin"],
    },
    DraftType {
        extension: "rb",
        name: "Ruby",
        aliases: &["ruby"],
    },
    DraftType {
        extension: "php",
        name: "PHP",
        aliases: &[],
    },
    DraftType {
        extension: "lua",
        name: "Lua",
        aliases: &[],
    },
    DraftType {
        extension: "diff",
        name: "Diff",
        aliases: &["patch"],
    },
];

/// The type with exactly this extension, as draft documents are named.
pub(crate) fn by_extension(extension: &str) -> Option<&'static DraftType> {
    TYPES.iter().find(|kind| kind.extension == extension)
}

/// Recently chosen types first, then the rest in list order.
fn ordered(session: &Path) -> Vec<&'static DraftType> {
    let recent: Vec<&'static DraftType> = std::fs::read_to_string(session.join(RECENT))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| by_extension(line.trim()))
        .take(RECENT_KEPT)
        .collect();
    let mut all = Vec::with_capacity(TYPES.len());
    for kind in recent.into_iter().chain(TYPES.iter()) {
        if !all.contains(&kind) {
            all.push(kind);
        }
    }
    all
}

/// Remember a chosen type for the picker. Losing this list loses nothing else.
fn remember(session: &Path, kind: &DraftType) -> anyhow::Result<()> {
    use std::io::Write as _;
    let mut kept = vec![kind.extension];
    for listed in ordered(session).into_iter().take(RECENT_KEPT) {
        if !kept.contains(&listed.extension) {
            kept.push(listed.extension);
        }
    }
    kept.truncate(RECENT_KEPT);
    let mut next = tempfile::NamedTempFile::new_in(session)?;
    for extension in kept {
        writeln!(next, "{extension}")?;
    }
    next.persist(session.join(RECENT))?;
    Ok(())
}

/// Give the draft document `file` the type `kind`, keeping its text. `None`
/// while an editor still holds it (the caller retries). The newest text is
/// on disk first: an unsaved recovery journal is saved through the ordinary
/// safe-save path, and the editor lock is held through the rename.
pub(super) fn retype(
    session: &Path,
    file: &Path,
    kind: &DraftType,
) -> anyhow::Result<Option<PathBuf>> {
    let target = discard::Target::verify(session, file)?;
    let from_name = target
        .file
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("Invalid draft document name"))?;
    let to_name = kind.file_name();
    let renamed = target.folder().join(&to_name);
    if renamed == target.file {
        return Ok(Some(renamed));
    }
    if let Some(sibling) = ambiguous_sibling_name(target.folder(), from_name)? {
        if sibling == to_name {
            anyhow::bail!("The draft already holds a file named «{to_name}»");
        }
        anyhow::bail!(
            "The draft folder also holds «{sibling}»; rename or remove it before changing the draft’s type"
        );
    }
    let state = recovery_directory(&target.session);
    match discard::real_directory(&state) {
        Ok(real) => ensure!(real, "Invalid editor recovery folder"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if FileEditor::editor_active(&target.file, &state)? {
        return Ok(None);
    }
    if FileEditor::has_unsaved_draft(&target.file, &state)? {
        let mut editor = FileEditor::open(&target.file, &state)?;
        ensure!(
            editor.save()? == Save::Saved,
            "Resolve the draft’s conflicting edits before changing its type"
        );
    }
    let Some(_claim) = FileEditor::claim_idle_for_removal(&target.file, &state)? else {
        return Ok(None);
    };
    target.verify_unchanged()?;
    rename_document(&target, from_name, &to_name)?;
    Ok(Some(renamed))
}

#[cfg(all(test, unix))]
thread_local! {
    /// Makes the next post-commit directory flush fail so tests can verify
    /// that a committed atomic move is not reported as leaving the old name.
    static FAIL_DIR_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Atomically move `from_name` to `to_name` inside the verified draft folder
/// without ever replacing an existing file. Fails safely if the platform or
/// filesystem cannot provide an atomic no-replace move.
fn rename_document(target: &discard::Target, from_name: &str, to_name: &str) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use anyhow::Context as _;
        use rustix::fs::{
            open, openat, renameat_with, statat, AtFlags, FileType, Mode, OFlags, RenameFlags,
        };
        let id = target
            .folder()
            .file_name()
            .context("Missing draft identifier")?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let state = std::fs::File::from(open(&target.session, flags, Mode::empty())?);
        let drafts = std::fs::File::from(openat(&state, DIRECTORY, flags, Mode::empty())?);
        let folder = std::fs::File::from(openat(&drafts, id, flags, Mode::empty())?);
        let source_stat = statat(&folder, from_name, AtFlags::SYMLINK_NOFOLLOW)?;
        ensure!(
            FileType::from_raw_mode(source_stat.st_mode) == FileType::RegularFile,
            "Invalid draft document"
        );
        let meta_stat = statat(&folder, META, AtFlags::SYMLINK_NOFOLLOW)?;
        ensure!(
            FileType::from_raw_mode(meta_stat.st_mode) == FileType::RegularFile,
            "Invalid draft metadata"
        );
        for candidate in TYPES {
            let name = candidate.file_name();
            if name == from_name {
                continue;
            }
            match statat(&folder, &name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) => {
                    if name == to_name {
                        anyhow::bail!("The draft already holds a file named «{to_name}»");
                    }
                    anyhow::bail!(
                        "The draft folder also holds «{name}»; rename or remove it before changing the draft’s type"
                    );
                }
                Err(rustix::io::Errno::NOENT) => {}
                Err(error) => return Err(error.into()),
            }
        }
        match renameat_with(&folder, from_name, &folder, to_name, RenameFlags::NOREPLACE) {
            Ok(()) => {}
            Err(rustix::io::Errno::EXIST) => {
                anyhow::bail!("The draft already holds a file named «{to_name}»");
            }
            Err(error) => return Err(error.into()),
        }
        // The atomic move has committed even if a later directory flush fails.
        #[cfg(test)]
        let synced = if FAIL_DIR_SYNC.with(|fail| fail.replace(false)) {
            Err(std::io::Error::other("injected dir sync failure"))
        } else {
            folder.sync_all()
        };
        #[cfg(not(test))]
        let synced = folder.sync_all();
        if let Err(error) = synced {
            diagnostic_error!("Cannot flush draft type change: {error}");
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
        let parent = drafts_directory(&target.session);
        ensure!(
            discard::real_directory(&parent)?
                && discard::real_directory(target.folder())?
                && std::fs::symlink_metadata(&target.file)?.is_file(),
            "Invalid draft storage folder"
        );
        if let Some(sibling) = ambiguous_sibling_name(target.folder(), from_name)? {
            if sibling == to_name {
                anyhow::bail!("The draft already holds a file named «{to_name}»");
            }
            anyhow::bail!(
                "The draft folder also holds «{sibling}»; rename or remove it before changing the draft’s type"
            );
        }
        let wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        };
        let from = wide(&target.file);
        let to = wide(&target.folder().join(to_name));
        // No COPY_ALLOWED or REPLACE_EXISTING: refuse cross-volume moves and collisions.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                anyhow::bail!("The draft already holds a file named «{to_name}»");
            }
            return Err(error.into());
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, from_name, to_name);
        anyhow::bail!("Atomic draft type change is unavailable on this platform");
    }
    Ok(())
}

/// The exact pane, document path, and navigation generation a type-change
/// picker or async rename belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChangeTarget {
    pane: reader_panes::PaneId,
    root: PathBuf,
    rel: String,
    generation: u64,
    preparation_generation: u64,
}

impl ChangeTarget {
    fn capture(reader: &Reader) -> Self {
        Self {
            pane: reader.pane.id(),
            root: reader.vault_root.clone(),
            rel: reader.selected_file().to_owned(),
            generation: reader.pane.navigation.generation,
            preparation_generation: reader.pane.navigation.preparation_generation,
        }
    }

    fn matches(&self, reader: &Reader) -> bool {
        reader.pane.id() == self.pane
            && reader.vault_root == self.root
            && reader.selected_file() == self.rel
            && reader.pane.navigation.generation == self.generation
            && reader.pane.navigation.preparation_generation == self.preparation_generation
    }
}

/// What a chosen type is for.
#[derive(Clone, PartialEq, Eq)]
enum Purpose {
    New,
    Change(ChangeTarget),
}

pub(crate) struct TypePicker {
    reader: WeakEntity<Reader>,
    purpose: Purpose,
    types: Vec<&'static DraftType>,
    matches: Vec<&'static DraftType>,
    current: Option<&'static DraftType>,
    selected: usize,
    scroll: ScrollHandle,
    focus_on_mount: bool,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl TypePicker {
    fn new(
        reader: WeakEntity<Reader>,
        purpose: Purpose,
        types: Vec<&'static DraftType>,
        current: Option<&'static DraftType>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Type or extension…"));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.filter(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.accept(window, cx),
                _ => {}
            });
        Self {
            reader,
            purpose,
            matches: types.clone(),
            types,
            current,
            selected: 0,
            scroll: ScrollHandle::new(),
            focus_on_mount: true,
            input,
            _subscription: subscription,
        }
    }

    fn filter(&mut self, cx: &App) {
        let query = self.input.read(cx).value().to_string();
        self.matches = self
            .types
            .iter()
            .copied()
            .filter(|kind| kind.matches(&query))
            .collect();
        self.selected = 0;
        self.scroll.scroll_to_top_of_item(0);
    }

    pub(super) fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.matches.is_empty() {
            self.selected = self
                .selected
                .saturating_add_signed(delta)
                .min(self.matches.len() - 1);
        }
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.reader.update(cx, |reader, cx| {
            reader.open_drafts.type_picker = None;
            reader.focus_handle.focus(window, cx);
            cx.notify();
        });
    }

    pub(super) fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&kind) = self.matches.get(self.selected) else {
            return;
        };
        let purpose = self.purpose.clone();
        let _ = self.reader.update(cx, |reader, cx| {
            reader.open_drafts.type_picker = None;
            reader.focus_handle.focus(window, cx);
            match purpose {
                Purpose::New => reader.new_untitled_of_type(kind, window, cx),
                Purpose::Change(target) => {
                    reader.change_draft_type_for(kind, Some(target), window, cx)
                }
            }
            cx.notify();
        });
    }
}

impl Render for TypePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_on_mount) {
            let input = self.input.clone();
            window.defer(cx, move |window, cx| {
                input.update(cx, |input, cx| input.focus(window, cx))
            });
        }
        let p = brand::palette(cx);
        let title = match self.purpose {
            Purpose::New => "New draft of type",
            Purpose::Change(_) => "Change draft type",
        };
        let rows: Vec<(String, bool)> = self
            .matches
            .iter()
            .map(|kind| (kind.label(), Some(*kind) == self.current))
            .collect();
        v_flex()
            .id("draft-type-picker")
            .debug_selector(|| "draft-type-picker".into())
            .occlude()
            .on_prepaint(gpui_base::GlobalState::record_native_overlay)
            .w(px(320.))
            .p_2()
            .gap_2()
            .rounded_lg()
            .shadow_lg()
            .bg(p.surface)
            .text_color(p.text)
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .key_context("DraftTypePicker")
            .on_action(cx.listener(|this, _: &TypeAccept, window, cx| this.accept(window, cx)))
            .on_action(cx.listener(|this, _: &TypeNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &TypePrevious, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &CloseTypePicker, window, cx| this.close(window, cx)))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(p.text_muted)
                    .child(title),
            )
            .child(Input::new(&self.input).prefix(Icon::new(IconName::Search).small()))
            .child(
                v_flex()
                    .id("draft-type-results")
                    .track_scroll(&self.scroll)
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .when(self.matches.is_empty(), |d| {
                        d.child(div().py_2().text_color(p.text_muted).child("—"))
                    })
                    .children(rows.into_iter().enumerate().map(|(i, (label, current))| {
                        h_flex()
                            .id(("draft-type", i))
                            .debug_selector(move || format!("draft-type-{i}"))
                            .px_2()
                            .py_1()
                            .gap_2()
                            .rounded_md()
                            .cursor_pointer()
                            .when(i == self.selected, |d| d.bg(p.selected))
                            .hover(move |d| d.bg(p.selected))
                            .child(div().flex_1().min_w_0().text_ellipsis().child(label))
                            .when(current, |d| d.child(Icon::new(IconName::Check).small()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.selected = i;
                                this.accept(window, cx);
                            }))
                    })),
            )
    }
}

impl Reader {
    pub(crate) fn render_draft_type_picker(&self, window: &Window) -> Option<impl IntoElement> {
        self.open_drafts.type_picker.as_ref().map(|picker| {
            let viewport = window.viewport_size();
            anchored()
                .position(point(
                    ((viewport.width - px(320.)) / 2.).max(px(12.)),
                    px(96.),
                ))
                .snap_to_window_with_margin(px(12.))
                .child(picker.clone())
        })
    }

    fn open_type_picker(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_directory.clone() else {
            reader_toast::error(
                "Draft storage is unavailable, so no draft type can be chosen.",
                window,
                cx,
            );
            return;
        };
        let current = match &purpose {
            Purpose::New => None,
            Purpose::Change(_) => match self.current_draft() {
                Some(folder) => by_extension(&document_extension(&folder)),
                None => {
                    reader_toast::error("Change type works on a scratch draft.", window, cx);
                    return;
                }
            },
        };
        let reader = cx.weak_entity();
        let types = ordered(&session);
        let picker = cx.new(|cx| TypePicker::new(reader, purpose, types, current, window, cx));
        self.open_drafts.type_picker = Some(picker);
        cx.notify();
    }

    fn stop_watching_draft(&mut self) {
        self.watcher = None;
        self.watcher_generation = self.watcher_generation.wrapping_add(1);
        self.watcher_poll_active = false;
        self.open_note_watch = None;
    }

    /// «New draft of type…»: choose a type, then a draft of it opens.
    pub(crate) fn choose_new_draft_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_type_picker(Purpose::New, window, cx);
    }

    /// «Change type…» on the scratch draft on screen.
    pub(crate) fn choose_draft_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = ChangeTarget::capture(self);
        self.open_type_picker(Purpose::Change(target), window, cx);
    }

    fn remember_draft_type(&self, kind: &'static DraftType, cx: &mut Context<Self>) {
        if let Some(session) = self.session_directory.clone() {
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = remember(&session, kind) {
                        diagnostic_error!("Could not remember the draft type: {error:#}");
                    }
                })
                .detach();
        }
    }

    pub(crate) fn new_untitled_of_type(
        &mut self,
        kind: &'static DraftType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_draft_type(kind, cx);
        self.new_untitled_typed(kind, window, cx);
    }

    /// Give the draft on screen another type. Its editor saves and lets go
    /// first; the rename runs off the UI thread; the window then shows the
    /// draft under its new name, or the unchanged draft when it failed.
    #[cfg(test)]
    pub(crate) fn change_draft_type(
        &mut self,
        kind: &'static DraftType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_draft_type_for(kind, None, window, cx);
    }

    fn change_draft_type_for(
        &mut self,
        kind: &'static DraftType,
        expected: Option<ChangeTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if expected
            .as_ref()
            .is_some_and(|target| !target.matches(self))
        {
            return;
        }
        let (Some(folder), Some(session)) = (self.current_draft(), self.session_directory.clone())
        else {
            reader_toast::error("Change type works on a scratch draft.", window, cx);
            return;
        };
        let file = document(&folder);
        if file
            .file_name()
            .is_some_and(|name| *name == *kind.file_name())
        {
            return;
        }
        if discard::pending(&file, cx) {
            return;
        }
        if self.draft_open_elsewhere(&folder, cx) {
            reader_toast::error(
                "This draft is also open in another window. Close it there, then change its type here.",
                window,
                cx,
            );
            return;
        }
        if !self.release_draft_editor(&file, cx) {
            reader_toast::error(
                "Resolve the draft’s pending edits before changing its type.",
                window,
                cx,
            );
            return;
        }
        self.remember_draft_type(kind, cx);
        let origin_target = ChangeTarget::capture(self);
        // The old name goes away on purpose: this window must not take that
        // for an outside deletion and ask to save the draft elsewhere. Loading
        // the draft again (new name, or the old one after a failure) starts
        // fresh watchers.
        self.stop_watching_draft();
        let executor = cx.background_executor().clone();
        let original = file.clone();
        let renamed = executor.clone().spawn(async move {
            for _ in 0..40 {
                if let Some(renamed) = retype(&session, &original, kind)? {
                    return Ok(renamed);
                }
                executor.timer(Duration::from_millis(50)).await;
            }
            anyhow::bail!("The draft still has an active editor. Close it and try again.")
        });
        cx.spawn_in(window, async move |this, cx| {
            let renamed = renamed.await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if origin_target.matches(this) {
                    let open = match &renamed {
                        Ok(renamed) => renamed.clone(),
                        Err(_) => file.clone(),
                    };
                    // Leaving this exact file was authorized by the type change,
                    // as Discard does: the navigation guard would otherwise find
                    // the old name missing and ask to save the draft elsewhere.
                    this.pane.deleted_note = None;
                    this.continue_deleted_navigation(
                        Box::new(move |this, window, cx| {
                            this.start_loading(
                                Opts {
                                    open_path: Some(open),
                                    single_file: true,
                                    created_note: true,
                                    ..Default::default()
                                },
                                window,
                                cx,
                            )
                        }),
                        window,
                        cx,
                    );
                    match renamed {
                        Ok(_) => reader_toast::transient(
                            format!("Draft type: {}", kind.name),
                            window,
                            cx,
                        ),
                        Err(error) => {
                            diagnostic_error!("Could not change the draft type: {error:#}");
                            reader_toast::error(
                                format!("The draft keeps its type and text. {error:#}"),
                                window,
                                cx,
                            );
                        }
                    }
                } else if let Err(error) = renamed {
                    diagnostic_error!("Could not change the draft type: {error:#}");
                }
                this.load_open_drafts(cx);
                let source = cx.entity_id();
                cx.defer(move |cx| {
                    reader_open_drafts::refresh_scratch_windows(source, cx);
                    reader_open_windows::record_soon(cx);
                });
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn draft(kind: &DraftType) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        std::fs::create_dir_all(&session).unwrap();
        let session = session.canonicalize().unwrap();
        let file = create_typed(&session, None, kind).unwrap();
        (temp, session, file)
    }

    #[test]
    fn every_type_is_highlighted_by_the_code_viewer() {
        for kind in TYPES.iter().filter(|kind| kind.extension != "md") {
            assert!(
                crate::reader_code_file::language(&kind.file_name()).is_some(),
                "{} must open as a code file",
                kind.extension
            );
            assert!(is_document_name(&kind.file_name()));
        }
        assert!(is_document_name(FILE));
        assert!(!is_document_name("Untitled.png"));
        assert!(!is_document_name("Other.js"));
        let mut extensions: Vec<_> = TYPES.iter().map(|kind| kind.extension).collect();
        extensions.sort_unstable();
        extensions.dedup();
        assert_eq!(extensions.len(), TYPES.len(), "extensions are unique");
    }

    #[test]
    fn typing_filters_by_extension_name_or_language() {
        let find = |query: &str| -> Vec<&str> {
            TYPES
                .iter()
                .filter(|kind| kind.matches(query))
                .map(|kind| kind.extension)
                .collect()
        };
        assert_eq!(find("javas"), ["js"]);
        assert_eq!(find(".py"), ["py"]);
        assert_eq!(find("yml"), ["yaml"]);
        assert_eq!(find("JSON"), ["json"]);
        assert_eq!(find("").len(), TYPES.len());
    }

    #[test]
    fn recent_types_come_first() {
        let (_temp, session, _) = draft(&MARKDOWN);
        assert_eq!(ordered(&session)[0].extension, "md");
        remember(&session, by_extension("json").unwrap()).unwrap();
        remember(&session, by_extension("js").unwrap()).unwrap();
        let order: Vec<_> = ordered(&session).iter().map(|k| k.extension).collect();
        assert_eq!(&order[..3], ["js", "json", "md"]);
        assert_eq!(order.len(), TYPES.len(), "no duplicates");
    }

    #[test]
    fn a_draft_is_created_as_its_type_and_saved_with_its_extension() {
        let (_temp, session, file) = draft(by_extension("js").unwrap());
        assert_eq!(file.file_name().unwrap(), "Untitled.js");
        let folder = file.parent().unwrap();
        assert_eq!(document(folder), file);
        assert_eq!(document_extension(folder), "js");
        assert_eq!(default_label(folder), "Untitled.js");
        std::fs::write(&file, "const lantern = 42;\n").unwrap();
        assert_eq!(list(&session)[0].file, file);
        assert_eq!(
            suggested_name("const lantern = 42;\n", &default_stem(folder), "js"),
            "Untitled.js"
        );
        assert_eq!(
            typed_destination(PathBuf::from("/somewhere/lantern"), folder),
            PathBuf::from("/somewhere/lantern.js")
        );
        assert_eq!(
            typed_destination(PathBuf::from("/somewhere/lantern.mjs"), folder),
            PathBuf::from("/somewhere/lantern.mjs")
        );
    }

    #[test]
    fn change_type_keeps_the_text_under_the_new_name() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "const lantern = 42;\n").unwrap();
        let js = by_extension("js").unwrap();
        let renamed = retype(&session, &file, js).unwrap().unwrap();
        assert_eq!(renamed.file_name().unwrap(), "Untitled.js");
        assert!(!file.exists());
        assert_eq!(
            std::fs::read_to_string(&renamed).unwrap(),
            "const lantern = 42;\n"
        );
        let folder = renamed.parent().unwrap();
        assert_eq!(document(folder), renamed);
        assert_eq!(attachments(folder).unwrap(), []);
        assert_eq!(list(&session).len(), 1);
        assert_eq!(list(&session)[0].file, renamed);
        // And back: Markdown is just another type.
        let back = retype(&session, &renamed, &MARKDOWN).unwrap().unwrap();
        assert_eq!(back, file);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "const lantern = 42;\n"
        );
    }

    #[test]
    fn change_type_saves_text_only_in_the_recovery_journal_first() {
        let (_temp, session, file) = draft(&MARKDOWN);
        let recovery = recovery_directory(&session);
        {
            let mut editor = FileEditor::open(&file, &recovery).unwrap();
            editor.set_text("{\"lantern\": 42}\n".into()).unwrap();
            // A crash before autosave: the text exists only in the journal.
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
        let json = by_extension("json").unwrap();
        let renamed = retype(&session, &file, json).unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(&renamed).unwrap(),
            "{\"lantern\": 42}\n"
        );
    }

    #[test]
    fn a_failed_rename_keeps_the_original_draft_and_text() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "keep me\n").unwrap();
        let folder = file.parent().unwrap();

        // A name already taken is never replaced.
        std::fs::write(folder.join("Untitled.py"), "other").unwrap();
        let py = by_extension("py").unwrap();
        assert!(retype(&session, &file, py).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me\n");
        assert_eq!(
            std::fs::read_to_string(folder.join("Untitled.py")).unwrap(),
            "other"
        );
        assert_eq!(document(folder), file);
    }

    #[test]
    fn retype_refuses_invalid_recovery_directory() {
        let (temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "keep me\n").unwrap();
        let recovery = recovery_directory(&session);
        #[cfg(unix)]
        {
            let outside = temp.path().join("outside-recovery");
            std::fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, &recovery).unwrap();
        }
        #[cfg(not(unix))]
        {
            let _ = &temp;
            std::fs::write(&recovery, "not a dir").unwrap();
        }
        let js = by_extension("js").unwrap();
        assert!(
            retype(&session, &file, js).is_err(),
            "retype must refuse a non-real editor-drafts directory"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me\n");
        assert!(!file.parent().unwrap().join("Untitled.js").exists());
    }

    #[cfg(unix)]
    #[test]
    fn retype_post_commit_dir_sync_error_returns_new_path() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "const lantern = 42;\n").unwrap();
        let js = by_extension("js").unwrap();

        FAIL_DIR_SYNC.with(|fail| fail.set(true));
        let renamed = retype(&session, &file, js)
            .expect("post-commit dir sync failure must not report a failed move")
            .expect("rename committed");
        assert_eq!(renamed.file_name().unwrap(), "Untitled.js");
        assert!(!file.exists(), "old name is gone after atomic move");
        assert_eq!(
            std::fs::read_to_string(&renamed).unwrap(),
            "const lantern = 42;\n"
        );
        // The renamed file has a single link and remains editable.
        let recovery = recovery_directory(&session);
        let editor = FileEditor::open(&renamed, &recovery).unwrap();
        drop(editor);
    }

    #[test]
    fn retype_refuses_ambiguous_recognized_sibling() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "markdown draft\n").unwrap();
        let folder = file.parent().unwrap();
        let attachment = folder.join("Untitled.txt");
        std::fs::write(&attachment, "plain attachment\n").unwrap();

        let js = by_extension("js").unwrap();
        assert!(
            retype(&session, &file, js).is_err(),
            "ambiguous Untitled.txt sibling must block retype"
        );
        assert!(file.is_file());
        assert!(!folder.join("Untitled.js").exists());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "markdown draft\n");
        assert_eq!(
            std::fs::read_to_string(&attachment).unwrap(),
            "plain attachment\n"
        );
        assert_eq!(
            authoritative_document_name(folder).as_deref(),
            Some("Untitled.md")
        );

        // If two non-Markdown recognized files exist without Untitled.md,
        // neither is silently promoted as the authoritative document.
        std::fs::remove_file(&file).unwrap();
        std::fs::write(folder.join("Untitled.js"), "js text\n").unwrap();
        assert_eq!(authoritative_document_name(folder), None);
        assert!(list(&session).is_empty());
    }

    #[test]
    fn windows_default_shortcut_avoids_pinyin_and_reserved_chords() {
        assert_ne!(NEW_OF_TYPE_KEY_WINDOWS, "ctrl-shift-b");
        assert_ne!(NEW_OF_TYPE_KEY_WINDOWS, "ctrl-shift-f");
        assert_ne!(NEW_OF_TYPE_KEY_WINDOWS, "ctrl-shift-n");
        let stroke = gpui::Keystroke::parse(NEW_OF_TYPE_KEY_WINDOWS).unwrap();
        assert!(!(stroke.modifiers.control && stroke.modifiers.alt));
        assert!(!(stroke.modifiers.alt && stroke.modifiers.shift));
    }

    #[test]
    fn change_type_waits_for_an_open_editor() {
        let (_temp, session, file) = draft(&MARKDOWN);
        let recovery = recovery_directory(&session);
        let editor = FileEditor::open(&file, &recovery).unwrap();
        let js = by_extension("js").unwrap();
        assert_eq!(retype(&session, &file, js).unwrap(), None);
        assert!(file.is_file());
        drop(editor);
        assert!(retype(&session, &file, js).unwrap().is_some());
    }
}
