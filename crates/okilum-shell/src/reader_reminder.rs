//! Remind me on <date>: a selected date becomes a Tasks line in the reminders
//! note (#724). The note is plain Markdown; nothing here is a private database.
use super::*;
use gpui_component::input::EditorState;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::native_menu::NativeMenu;
use gpui_component::{notification::Notification, WindowExt};
#[cfg(any(unix, windows))]
use okilum_core::reminder_append::write::{self, Receipt};
#[cfg(any(test, feature = "reader-test-support"))]
use okilum_core::reminder_task;
use okilum_core::{reminder_context, reminder_dates};

gpui::actions!(reader_reminder, [CopyLinkToLine]);

#[cfg(any(unix, windows))]
mod confirm;
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
#[cfg(any(unix, windows))]
mod selection;

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = reader_reminder, no_json, no_register)]
pub(super) struct RemindOnSelection {
    #[cfg(any(unix, windows))]
    request: Option<selection::Request>,
}

struct ReminderToast;

fn today() -> time::Date {
    time::OffsetDateTime::now_local()
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
        .date()
}

pub(super) use okilum_shell_text::reader_reminder_menu::date_label;
use okilum_shell_text::reader_reminder_menu::{editor_entries, Command, Entry};

/// The Read background menu: a selected date, or with nothing selected the
/// date under the right press at `position` (#724).
#[cfg(any(unix, windows))]
pub(super) fn menu_at(
    menu: PopupMenu,
    reader: &WeakEntity<Reader>,
    position: Point<Pixels>,
    cx: &App,
) -> PopupMenu {
    let Some(view) = reader.upgrade() else {
        return menu;
    };
    let Some(request) = selection::Request::read_at(view.read(cx), position, cx) else {
        return menu;
    };
    let date = request.date();
    let reader = reader.clone();
    let label = format!("Remind me on {}", date_label(date));
    menu.item(
        PopupMenuItem::element(move |_, _| {
            div()
                .debug_selector(|| "remind-me-item".into())
                .child(label.clone())
        })
        .on_click(move |_, window, cx| {
            let _ = reader.update(cx, |this, cx| {
                confirm::open(request.clone(), this, window, cx)
            });
        }),
    )
}

#[cfg(any(test, feature = "reader-test-support"))]
thread_local! {
    /// How many times the real builder ran: a right-click test must prove the
    /// callback was reached, or "no panic" would prove nothing.
    pub(super) static MENU_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

use okilum_shell_text::reader_reminder_dates::MAX_DATE_BYTES;

/// Plain `Copy` data on purpose: the builder reads it with `Cell::get` and holds
/// no borrow. Keep it that way; a `RefCell` borrow held across the menu's
/// construction is the kind of re-entrancy that caused #955.
#[derive(Clone, Copy, Default)]
struct Facts {
    capabilities: gpui_base::input::InputContextMenuCapabilities,
    date: Option<time::Date>,
    /// The caret is in a fenced code block's body; whether it is open in an
    /// external editor (#1993).
    code_block: Option<bool>,
}

/// What the source editor's menu needs to know about the editor, kept current
/// outside the editor's own updates. `Editor::context_menu` runs its builder
/// while the editor state is being updated (the vendor defers it with
/// `defer_in`), where reading that state panics (#955). Observers run after an
/// update, when reading is allowed, so the builder only reads this snapshot.
#[derive(Clone, Default)]
pub(super) struct MenuFacts(
    std::rc::Rc<std::cell::Cell<Facts>>,
    reader_image_actions::SourceFacts,
    std::rc::Rc<std::cell::RefCell<Option<MenuSource>>>,
    #[cfg(any(unix, windows))] std::rc::Rc<std::cell::RefCell<Option<selection::Request>>>,
);

struct MenuSource {
    source: okilum_shell_editor::projection::SourceSnapshot,
    cursor: usize,
    selection: std::ops::Range<usize>,
    reader: WeakEntity<Reader>,
    markdown: bool,
}

impl MenuFacts {
    /// Read the mirrored capabilities; menu builders must not borrow the input.
    pub(super) fn editable(&self) -> bool {
        let capabilities = self.0.get().capabilities;
        !capabilities.is_disabled() && !capabilities.is_readonly()
    }

    /// The caret and the text revision it is in, as last mirrored.
    pub(super) fn caret(&self) -> Option<(okilum_shell_editor::projection::SourceStamp, usize)> {
        self.2
            .borrow()
            .as_ref()
            .map(|source| (source.source.stamp, source.cursor))
    }

    #[cfg(any(test, feature = "reader-test-support"))]
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn date(&self) -> Option<time::Date> {
        self.0.get().date
    }

    #[cfg(any(test, feature = "reader-test-support"))]
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn code_block(&self, cx: &App) -> Option<bool> {
        self.prepare(cx);
        self.0.get().code_block
    }

    pub(super) fn watch(
        reader: &Reader,
        input: &Entity<EditorState>,
        markdown: bool,
        cx: &mut Context<Reader>,
    ) -> (Self, Subscription) {
        let facts = Self::default();
        facts.refresh(reader, input, markdown, cx);
        let mirror = facts.clone();
        let subscription = cx.observe(input, move |reader, input, cx| {
            mirror.refresh(reader, &input, markdown, cx)
        });
        (facts, subscription)
    }

    fn refresh(
        &self,
        reader: &Reader,
        input: &Entity<EditorState>,
        markdown: bool,
        cx: &Context<Reader>,
    ) {
        #[cfg(test)]
        let _work = crate::reader_editor::work::scope();
        let state = input.read(cx);
        // A selected date, or with nothing selected the date under the caret
        // (a right press moves the caret first): bounded work either way.
        #[cfg(any(unix, windows))]
        let request = (markdown && state.selected_range().len() <= MAX_DATE_BYTES)
            .then(|| selection::Request::editor(reader, input, state))
            .flatten();
        #[cfg(any(unix, windows))]
        let date = request.as_ref().map(selection::Request::date);
        #[cfg(not(any(unix, windows)))]
        let date = None;
        *self.2.borrow_mut() = Some(MenuSource {
            source: state.source_snapshot(),
            cursor: state.cursor(),
            selection: state.selected_range(),
            reader: cx.entity().downgrade(),
            markdown,
        });
        #[cfg(any(unix, windows))]
        {
            *self.3.borrow_mut() = request;
        }
        let code_block = None;
        self.0.set(Facts {
            capabilities: state.context_menu_capabilities(),
            date,
            code_block,
        });
    }
    fn prepare(&self, cx: &App) {
        let source = self.2.borrow();
        let Some(source) = source.as_ref() else {
            return;
        };
        let Ok(reader) = source.reader.upgrade().ok_or(()) else {
            return;
        };
        let reader = reader.read(cx);
        self.1
            .refresh_snapshot(reader, &source.source, source.cursor, source.markdown);
        let mut facts = self.0.get();
        facts.code_block = (source.markdown
            && source.source.text.len() <= okilum_core::source_classifier::MAX_BYTES)
            .then(|| reader.external_block_fact(&source.source.text, source.cursor))
            .flatten();
        self.0.set(facts);
    }
}

pub(super) fn editor_menu(menu: NativeMenu, facts: &MenuFacts, cx: &App) -> NativeMenu {
    facts.prepare(cx);
    use gpui_base::input::{Copy, Cut, GoToDefinition, Paste, SelectAll, ToggleCodeActions};
    #[cfg(any(test, feature = "reader-test-support"))]
    MENU_BUILDS.with(|builds| builds.set(builds.get() + 1));
    #[cfg(all(feature = "reader-test-support", not(test), any(unix, windows)))]
    fixture::record_editor_request(facts.3.borrow().clone());
    let Facts {
        capabilities,
        date,
        code_block,
    } = facts.0.get();
    let editor = code_block.map(|_| crate::reader_editor::external_editor_label(cx));
    // Rich-text-only and image clipboards paste too (#1602).
    let clipboard = cx.read_from_clipboard().is_some()
        || cx
            .try_global::<crate::note_paste::ManagedNoteClipboard>()
            .is_some_and(|clipboard| clipboard.0.has_content());
    let code_block = code_block.zip(editor.as_deref());
    let (markdown, web_search) = facts.2.borrow().as_ref().map_or((false, None), |s| {
        let live = s.reader.upgrade().filter(|_| s.markdown);
        let live = live.and_then(|reader| reader.read(cx).live_preview_parse());
        let live = live.as_ref().map(|parsed| parsed.as_deref());
        (
            s.markdown,
            okilum_shell_text::web_search::editor_search_url(&s.source, s.selection.clone(), live),
        )
    });
    let menu = editor_entries(&capabilities, clipboard, date, code_block)
        .into_iter()
        .fold(menu, |menu, entry| match entry {
            Entry::Separator => menu.separator(),
            Entry::Item {
                label,
                disabled,
                command,
            } => {
                let action: Box<dyn gpui::Action> = match command {
                    Command::GoToDefinition => Box::new(GoToDefinition),
                    Command::ShowCodeActions => Box::new(ToggleCodeActions),
                    Command::Cut => Box::new(Cut),
                    Command::Copy => Box::new(Copy),
                    Command::Paste => Box::new(Paste),
                    Command::PastePlain => Box::new(crate::note_paste::PasteAsPlainText),
                    Command::PasteTitledLink => Box::new(crate::note_paste::PasteAsTitledLink),
                    Command::PasteFromJira => Box::new(crate::note_paste::PasteFromJira),
                    Command::SelectAll => Box::new(SelectAll),
                    Command::CopyLinkToLine => Box::new(CopyLinkToLine),
                    Command::Remind => Box::new(RemindOnSelection {
                        #[cfg(any(unix, windows))]
                        request: facts.3.borrow().clone(),
                    }),
                    Command::OpenBlockExternally => {
                        Box::new(crate::reader_editor::OpenBlockExternally)
                    }
                    Command::StopBlockExternally => {
                        Box::new(crate::reader_editor::StopBlockExternally)
                    }
                };
                let menu = menu.menu_with_disabled(label, disabled, action);
                let menu = if command == Command::Copy && markdown {
                    menu.menu_with_disabled(
                        "Copy as Markdown",
                        disabled,
                        Box::new(crate::reader_read_menu::CopyAsMarkdown),
                    )
                    .menu_with_disabled(
                        "Copy as Jira",
                        false,
                        Box::new(crate::reader_read_menu::CopyAsJira),
                    )
                    .menu_with_disabled(
                        "Copy for agent",
                        disabled,
                        Box::new(crate::reader_agent_context::CopyForAgent),
                    )
                } else if command == Command::CopyLinkToLine && markdown {
                    menu.menu_with_disabled(
                        "Copy link to block",
                        false,
                        Box::new(crate::reader_block_link::CopyLinkToBlock),
                    )
                } else {
                    menu
                };
                match (command == Command::Copy)
                    .then(|| web_search.clone())
                    .flatten()
                {
                    Some(url) => menu.menu_with_disabled(
                        okilum_shell_text::web_search::LABEL,
                        false,
                        Box::new(crate::reader_read_menu::SearchTheWeb { url }),
                    ),
                    None => menu,
                }
            }
        });
    facts.1.menu(menu)
}

/// The editor's selection and its date, when the whole selection is one.
#[cfg(all(any(test, feature = "reader-test-support"), any(unix, windows)))]
#[cfg_attr(test, allow(dead_code))]
pub fn selected_date(state: &Entity<EditorState>, cx: &App) -> Option<(String, time::Date)> {
    let selection = state.read(cx).selected_text().to_string();
    let date = reminder_dates::parse(&selection, today())?;
    Some((selection, date))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn menu_at(
    menu: PopupMenu,
    _: &WeakEntity<Reader>,
    _: Point<Pixels>,
    _: &App,
) -> PopupMenu {
    menu
}

#[cfg(any(unix, windows))]
impl Reader {
    /// The selected text and its date, when the whole selection is one. The
    /// action needs a vault note to link back to: not single-file mode, and not
    /// an attachment preview.
    /// A link hovered in this document; one left over from a document that
    /// navigation replaced does not count.
    pub(super) fn pointer_on_link(&self) -> bool {
        self.pointer_link.as_ref().is_some_and(|(_, generation)| {
            *generation == self.pane.navigation.preparation_generation
        })
    }

    /// The hovered link when text is selected: the only case where the
    /// TextView's own link click does not run (#943).
    pub(super) fn hovered_link_with_selection(&self, cx: &App) -> Option<String> {
        if !self.pointer_on_link() || self.pane.content.read(cx).selected_text().is_empty() {
            return None;
        }
        self.pointer_link.as_ref().map(|(url, _)| url.clone())
    }

    pub(super) fn reminder_for_selection(&self, cx: &App) -> Option<(String, time::Date)> {
        // A right-click on a link belongs to the link's own menu (#943).
        if self.single_file
            || self.archive_state.is_archive()
            || self.pane.file_preview.is_some()
            || self.pane.current_rel.is_empty()
            || self.pointer_on_link()
        {
            return None;
        }
        let selection = self.pane.content.read(cx).selected_text();
        let date = reminder_dates::parse(&selection, today())?;
        Some((selection, date))
    }

    /// The menu action carries the original owner, source stamp and date.
    pub(super) fn remind_on_editor_selection(
        &mut self,
        action: &RemindOnSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(request) = &action.request {
            confirm::open(request.clone(), self, window, cx);
        }
    }

    /// Existing explicit caller compatibility; menu routes retain their own
    /// request at menu construction instead of recapturing the current note.
    #[cfg(any(test, feature = "reader-test-support"))]
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn add_reminder(
        &mut self,
        selection: String,
        date: time::Date,
        source: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        selection::Request::direct(self, selection, date, source).apply(self, window, cx);
    }

    fn announce_reminder(
        &mut self,
        receipt: Receipt,
        owner: selection::Owner,
        drafts: PathBuf,
        date: time::Date,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receipt = Arc::new(receipt);
        self.reminder_undo = Some(receipt.clone());
        let reader = cx.weak_entity();
        let announced = receipt.clone();
        window.push_notification(
            Notification::new()
                .id::<ReminderToast>()
                .message(format!("Reminder added for {}", date_label(date)))
                .placement(Anchor::BottomRight)
                .py_2()
                .autohide(false)
                .action(move |_, _, cx| {
                    let (reader, announced) = (reader.clone(), announced.clone());
                    let (owner, drafts) = (owner.clone(), drafts.clone());
                    reader_icon_button("undo-reminder", IconName::Undo2, "Undo", cx)
                        .debug_selector(|| "undo-reminder".into())
                        .on_click(move |_, window, cx| {
                            let _ = reader.update(cx, |this, cx| {
                                if !owner.current(this) {
                                    reader_toast::error(
                                        "Reminder Undo belongs to the previous note view.",
                                        window,
                                        cx,
                                    );
                                    return;
                                }
                                this.undo_reminder(&announced, &owner.root, &drafts, window, cx)
                            });
                        })
                }),
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(8)).await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if this
                    .reminder_undo
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &receipt))
                {
                    window.remove_notification::<ReminderToast>(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn undo_reminder(
        &mut self,
        announced: &Arc<Receipt>,
        root: &Path,
        drafts: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault_root != root
            || self
                .session_directory
                .as_ref()
                .map(|state| state.join("editor-drafts"))
                .as_deref()
                != Some(drafts)
        {
            reader_toast::error(
                "Reminder Undo belongs to the previous vault or app storage.",
                window,
                cx,
            );
            return;
        }
        // Only the most recent toast may undo; an older one is already stale.
        if !self
            .reminder_undo
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, announced))
        {
            return;
        }
        self.reminder_undo = None;
        window.remove_notification::<ReminderToast>(cx);
        let owner = selection::Owner::capture(self);
        let (receipt, root, drafts) = (announced.clone(), root.to_owned(), drafts.to_owned());
        let path = receipt.path().to_owned();
        let valid = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let expected = owner.clone();
        let revoke = valid.clone();
        let subscription = cx.observe_self(move |reader, _| {
            if !expected.current(reader) {
                revoke.store(false, std::sync::atomic::Ordering::Release);
            }
        });
        let released = valid.clone();
        let release =
            cx.on_release(move |_, _| released.store(false, std::sync::atomic::Ordering::Release));
        cx.spawn_in(window, async move |this, cx| {
            let allowed = valid.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    anyhow::ensure!(
                        allowed.load(std::sync::atomic::Ordering::Acquire),
                        "Reminder Undo view changed; source was kept"
                    );
                    receipt.undo(&root, &drafts)
                })
                .await;
            drop(subscription);
            drop(release);
            let _ = this.update_in_own_window(cx, |reader, window, cx| {
                #[cfg(any(test, feature = "reader-test-support"))]
                {
                    if cx.try_global::<selection::test_hooks::Harness>().is_none() {
                        cx.set_global(selection::test_hooks::Harness::default());
                    }
                    cx.global_mut::<selection::test_hooks::Harness>()
                        .undone
                        .push(result.is_ok());
                    cx.notify();
                }
                if !valid.load(std::sync::atomic::Ordering::Acquire) || !owner.current(reader) {
                    return;
                }
                match result {
                    Ok(()) => {
                        reader.refresh_reminder_source(&path, cx);
                        reader_toast::transient("Reminder removed", window, cx);
                    }
                    Err(error) => reader_toast::error(
                        format!("Cannot undo: {error:#}. The reminders note was kept."),
                        window,
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
