//! Image commands retain the clicked image and its owning note, never the
//! current file-manager selection or a basename guessed from a different note.
use super::*;
use gpui_component::{
    menu::{PopupMenu, PopupMenuItem},
    native_menu::NativeMenu,
};

pub(crate) mod metadata;
#[cfg(feature = "embed-native-harness")]
pub(super) mod native_harness;
mod source_hover;
pub(super) use source_hover::provider as source_hover;
mod save;
#[cfg(all(feature = "reader-test-support", not(test)))]
pub use save::fixture as save_fixture;

pub(super) use okilum_shell_viewers::reader_image_actions::{
    open_modifier, prepare, Command, ImageCommand, Prepared, Target,
};

/// Opt-in native QA diagnostics; never include paths or source text.
fn diagnostics(message: impl std::fmt::Display) {
    if std::env::var_os("OKILUM_EMBED_DIAGNOSTICS").is_some() {
        diagnostic_error!("embed-actions: {message}");
    }
}

pub(super) trait TargetExt {
    fn captured(reader: &Reader, url: Option<&str>) -> Target;
    fn matches(&self, reader: &Reader) -> bool;
    fn matches_accepted(&self, reader: &Reader, cx: &App) -> bool;
    fn reference(
        reader: &Reader,
        image: &okilum_core::render::image_reference::ImageReference,
    ) -> Target;
}

impl TargetExt for Target {
    fn captured(reader: &Reader, url: Option<&str>) -> Self {
        let parsed = url.and_then(|url| url::Url::parse(url).ok());
        let local = parsed.as_ref().and_then(|url| url.to_file_path().ok());
        let relative = parsed
            .as_ref()
            .and_then(|url| {
                okilum_core::render::image_reference::local_path(&reader.vault_root, url)
            })
            .as_ref()
            .and_then(|path| path.strip_prefix(&reader.vault_root).ok())
            .map(okilum_core::vault::note_path);
        let missing = url.and_then(okilum_core::render::unavailable_target);
        let remote = parsed
            .as_ref()
            .is_some_and(|url| matches!(url.scheme(), "https" | "http"));
        let placeholder = relative.is_some()
            && local
                .as_ref()
                .is_some_and(|path| reader.vault.cloud_placeholders.contains(path));
        Self {
            root: reader.vault_root.clone(),
            note: reader.pane.current_rel.clone(),
            generation: reader.pane.navigation.preparation_generation,
            url: (relative.is_some() || remote).then(|| url.unwrap().to_owned()),
            local,
            relative: relative.or(missing),
            placeholder,
            accepted_source: None,
        }
    }
    fn matches(&self, reader: &Reader) -> bool {
        self.root == reader.vault_root
            && self.note == reader.pane.current_rel
            && self.generation == reader.pane.navigation.preparation_generation
    }
    fn matches_accepted(&self, reader: &Reader, cx: &App) -> bool {
        self.matches(reader)
            && self.accepted_source.as_ref().is_none_or(|source| {
                reader.pane.editing.is_none()
                    && reader.pane.file_preview.is_none()
                    && !reader.pane.use_html
                    && reader.pane.content.read(cx).document_source().as_ref() == Some(source)
            })
    }
    fn reference(
        reader: &Reader,
        image: &okilum_core::render::image_reference::ImageReference,
    ) -> Self {
        Self::captured(
            reader,
            Some(
                &image
                    .url
                    .clone()
                    .unwrap_or_else(|| okilum_core::render::unavailable_file(&image.target)),
            ),
        )
    }
}

/// Called only by the native Reader renderer; Brain's image authority does not
/// pass a Reader here. Ordinary Live Preview presses still reach the editor.
pub(super) fn decorate(
    reader: WeakEntity<Reader>,
    url: &str,
    element: AnyElement,
    live: bool,
    cx: &App,
) -> AnyElement {
    let Some(entity) = reader.upgrade() else {
        return element;
    };
    let menu_open = entity.read(cx).file_menu.is_some();
    let target = Target::captured(entity.read(cx), Some(url));
    let open = target.clone();
    let menu_reader = reader.clone();
    div()
        .id(SharedString::from(format!("image-actions-{url}")))
        .debug_selector(|| "image-action-surface".into())
        .child(element)
        .when(live, |el| {
            el.children(target.relative.clone().map(|path| {
                div()
                    .debug_selector(|| "embed-path-caption".into())
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(path)
            }))
        })
        .when(!menu_open, |el| {
            el.tooltip({
                let target = target.clone();
                let reader = reader.clone();
                move |window, cx| metadata::tooltip(reader.clone(), target.clone(), window, cx)
            })
        })
        // A rendered block must claim its own commands before the enclosing
        // editor arms a second, native context menu for the same press.
        .capture_any_mouse_down(move |event, window, cx| {
            let command = match event.button {
                MouseButton::Right => None,
                MouseButton::Left
                    if open_modifier(platform::labels::Os::CURRENT, event.modifiers) =>
                {
                    Some(Command::Open)
                }
                _ => return,
            };
            cx.stop_propagation();
            let target = if command.is_some() {
                open.clone()
            } else {
                target.clone()
            };
            let result = menu_reader.update(cx, |reader, cx| match command {
                Some(command) => {
                    reader.image_command(&ImageCommand { target, command }, window, cx)
                }
                None => reader.image_menu(target, window, cx),
            });
            diagnostics(format_args!("image press dispatched={}", result.is_ok()));
        })
        .into_any_element()
}

/// Non-image attachments share the same captured identity and platform actions.
pub(super) fn attachment(reader: WeakEntity<Reader>, url: &str, cx: &App) -> Option<AnyElement> {
    let entity = reader.upgrade()?;
    let target = Target::captured(entity.read(cx), Some(url));
    if target.is_image() {
        return None;
    }
    let label = target.relative.clone()?;
    let element = h_flex()
        .gap_2()
        .py_2()
        .child(Icon::new(IconName::File).small())
        .child(label)
        .into_any_element();
    Some(decorate(reader, url, element, false, cx))
}

impl Reader {
    pub(super) fn open_source_image_at(
        &mut self,
        source: &str,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(image) = okilum_core::render::image_reference::references(
            source,
            &self.vault,
            &self.pane.current_rel,
        )
        .into_iter()
        .find(|image| image.range.contains(&offset)) else {
            return false;
        };
        self.image_command(
            &ImageCommand {
                target: Target::reference(self, &image),
                command: Command::Open,
            },
            window,
            cx,
        );
        true
    }

    fn image_menu(&mut self, mut target: Target, window: &mut Window, cx: &mut Context<Self>) {
        diagnostics(format_args!("image menu current={}", target.matches(self)));
        if !target.matches(self) {
            return;
        }
        if self.pane.editing.is_none() && self.pane.file_preview.is_none() && !self.pane.use_html {
            target.accepted_source = self.pane.content.read(cx).document_source();
        }
        let selection = reader_read_menu::snapshot(self, cx);
        let reader = cx.entity().downgrade();
        let selection_reader = reader.clone();
        let popup = PopupMenu::build(window, cx, move |mut menu, _, _| {
            if let Some(notice) = target.notice() {
                menu = menu.label(notice);
            }
            for (label, command, disabled) in target.entries() {
                let target = target.clone();
                let reader = reader.clone();
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        div()
                            .debug_selector(move || format!("image-menu-{label}"))
                            .child(label)
                    })
                    .disabled(disabled)
                    .on_click(move |_, window, cx| {
                        let _ = reader.update(cx, |reader, cx| {
                            reader.image_command(
                                &ImageCommand {
                                    target: target.clone(),
                                    command,
                                },
                                window,
                                cx,
                            )
                        });
                    }),
                );
            }
            if selection.is_some() {
                menu = menu.separator();
                menu = reader_read_menu::selection(menu, &selection_reader, selection);
            }
            menu
        });
        // Match the toolkit's popup ownership so active image tooltips cannot
        // cover the menu or arm a second editor context menu underneath it.
        let popup_context = gpui_base::GlobalState::register_deferred_popover(cx);
        cx.subscribe(&popup, move |reader, _, _: &DismissEvent, cx| {
            let _popup_context = &popup_context;
            diagnostics("image menu dismissed");
            reader.file_menu = None;
            cx.notify();
        })
        .detach();
        popup.focus_handle(cx).focus(window, cx);
        self.file_menu = Some((popup, window.mouse_position()));
        diagnostics("image menu opened");
        cx.notify();
    }

    pub(super) fn copy_preview_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self
            .pane
            .file_preview
            .as_ref()
            .filter(|preview| preview.image)
        else {
            return;
        };
        let Ok(url) = url::Url::from_file_path(&preview.path) else {
            return;
        };
        let target = Target::captured(self, Some(url.as_str()));
        self.image_command(
            &ImageCommand {
                target,
                command: Command::CopyImage,
            },
            window,
            cx,
        );
    }

    pub(super) fn image_command(
        &mut self,
        action: &ImageCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !action.target.matches_accepted(self, cx) {
            return;
        }
        let target = action.target.clone();
        let command = action.command;
        if target
            .entries()
            .iter()
            .any(|(_, candidate, disabled)| *candidate == command && *disabled)
        {
            reader_toast::transient(
                target
                    .notice()
                    .unwrap_or("This image action is unavailable."),
                window,
                cx,
            );
            return;
        }
        if command == Command::CopyRelative {
            if let Some(path) = &target.relative {
                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
            }
            return;
        }
        if command == Command::CopyAddress {
            if let Some(address) = &target.url {
                cx.write_to_clipboard(ClipboardItem::new_string(address.clone()));
            }
            return;
        }
        if command == Command::SaveAs {
            self.save_image_as(target, window, cx);
            return;
        }
        if command == Command::Sidebar {
            if let Some(relative) = &target.relative {
                self.reveal_in_tree(relative, window, cx);
            }
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let work = target.clone();
            let result = cx
                .background_executor()
                .spawn(async move { prepare(&work, command) })
                .await;
            let _ = this.update_in_own_window(cx, |reader, window, cx| {
                if !target.matches(reader) {
                    return;
                }
                match result {
                    Ok(Prepared::Path(path)) => match command {
                        Command::Reveal => reader_files::reveal(&path, window, cx),
                        Command::CopyPath => cx.write_to_clipboard(ClipboardItem::new_string(
                            okilum_core::vault::display_path(&path),
                        )),
                        _ => {
                            if let Ok(url) = url::Url::from_file_path(path) {
                                cx.open_url(url.as_str());
                            }
                        }
                    },
                    Ok(Prepared::Url(url)) => cx.open_url(&url),
                    Ok(Prepared::Image(bytes)) => cx.write_to_clipboard(ClipboardItem::new_image(
                        &gpui::Image::from_bytes(ImageFormat::Png, bytes),
                    )),
                    #[cfg(target_os = "macos")]
                    Ok(Prepared::Downloaded) => {
                        reader.queue_vault_mutation(
                            okilum_core::Changes {
                                changed: target.relative.clone().into_iter().collect(),
                                ..Default::default()
                            },
                            cx,
                        );
                        reader_toast::transient(
                            "Image downloaded. Its Open and Copy actions are now available.",
                            window,
                            cx,
                        );
                    }
                    Err(error) => {
                        reader_toast::error(format!("Image action failed: {error:#}"), window, cx)
                    }
                }
            });
        })
        .detach();
    }
}

#[derive(Clone, Default)]
pub(super) struct SourceFacts(Rc<std::cell::RefCell<SourceSnapshot>>);
#[derive(Default)]
struct SourceSnapshot {
    stamp: Option<okilum_shell_editor::projection::SourceStamp>,
    ranges: Vec<okilum_core::render::image_reference::ImageReference>,
    selected: Option<Target>,
    root: PathBuf,
    note: String,
    generation: u64,
}
impl SourceFacts {
    #[cfg_attr(not(test), allow(dead_code, reason = "exercised only by tests"))]
    pub(super) fn refresh(
        &self,
        reader: &Reader,
        input: &gpui_component::input::EditorState,
        markdown: bool,
    ) {
        self.refresh_snapshot(reader, &input.source_snapshot(), input.cursor(), markdown);
    }
    pub(super) fn refresh_snapshot(
        &self,
        reader: &Reader,
        source: &okilum_shell_editor::projection::SourceSnapshot,
        cursor: usize,
        markdown: bool,
    ) {
        let mut snapshot = self.0.borrow_mut();
        if !markdown {
            snapshot.selected = None;
            return;
        }
        let stamp = source.stamp;
        if snapshot.stamp != Some(stamp)
            || snapshot.root != reader.vault_root
            || snapshot.note != reader.pane.current_rel
            || snapshot.generation != reader.pane.navigation.preparation_generation
        {
            snapshot.ranges = if source.text.len() <= okilum_core::source_classifier::MAX_BYTES {
                okilum_core::render::image_reference::references(
                    &source.text,
                    &reader.vault,
                    &reader.pane.current_rel,
                )
            } else {
                Vec::new()
            };
            snapshot.stamp = Some(stamp);
            snapshot.root = reader.vault_root.clone();
            snapshot.note = reader.pane.current_rel.clone();
            snapshot.generation = reader.pane.navigation.preparation_generation;
        }
        snapshot.selected = snapshot
            .ranges
            .iter()
            .find(|image| image.range.contains(&cursor))
            .map(|image| Target::reference(reader, image));
    }
    pub(super) fn menu(&self, mut menu: NativeMenu) -> NativeMenu {
        let selected = self.0.borrow().selected.clone();
        if let Some(target) = selected {
            menu = menu.separator();
            if let Some(notice) = target.notice() {
                menu = menu.menu_with_disabled(
                    notice,
                    true,
                    Box::new(ImageCommand {
                        target: target.clone(),
                        command: Command::Open,
                    }),
                );
            }
            for (label, command, disabled) in target.entries() {
                menu = menu.menu_with_disabled(
                    label,
                    disabled,
                    Box::new(ImageCommand {
                        target: target.clone(),
                        command,
                    }),
                );
            }
        }
        menu
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 3)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[gpui::test]
    fn image_actions_copy_and_reveal_the_image_and_reject_a_different_note(
        cx: &mut TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let state = fixture.path().join("state");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("image.png"), png()).unwrap();
        let source = "# Images\n\n![[image.png]]\n";
        std::fs::write(root.join("note.md"), source).unwrap();
        std::fs::write(root.join("other.md"), "# Other\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            cx.set_reduce_motion(true);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("note.md".into()),
                        session_directory: Some(state),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.simulate_resize(size(px(1400.), px(960.)));
        visual.run_until_parked();
        let captured = reader.read_with(visual, |reader, _| {
            Target::captured(
                reader,
                Some(
                    url::Url::from_file_path(root.join("image.png"))
                        .unwrap()
                        .as_str(),
                ),
            )
        });
        let outside = fixture.path().join("private.png");
        std::fs::write(&outside, png()).unwrap();
        reader.read_with(visual, |reader, _| {
            let external = Target::captured(
                reader,
                Some(url::Url::from_file_path(&outside).unwrap().as_str()),
            );
            assert!(external.url.is_none() && external.relative.is_none());
            assert!(external.entries().iter().all(|(_, _, disabled)| *disabled));
            assert!(external.notice().unwrap().contains("outside this vault"));
            assert!(
                captured.url.is_some(),
                "positive control: in-vault image stays enabled"
            );
        });
        let bounds = visual.debug_bounds("image-action-surface").unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(
                reader.file_menu.is_some(),
                "rendered image opens its context menu"
            )
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            reader.image_command(
                &ImageCommand {
                    target: captured.clone(),
                    command: Command::CopyPath,
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                okilum_core::vault::display_path(&root.join("image.png"))
            )
        });
        reader.update_in(visual, |reader, window, cx| {
            reader.image_command(
                &ImageCommand {
                    target: captured.clone(),
                    command: Command::CopyImage,
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert!(cx
                .read_from_clipboard()
                .unwrap()
                .entries()
                .iter()
                .any(|entry| matches!(entry, ClipboardEntry::Image(_))))
        });
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx)
        });
        visual.run_until_parked();
        let input = reader.read_with(visual, |reader, _| reader.source_input().unwrap());
        let offset = source.find("image.png").unwrap();
        input.update(visual, |input, cx| {
            input.set_selected_range(offset..offset, cx)
        });
        visual.run_until_parked();
        let facts = SourceFacts::default();
        reader.read_with(visual, |reader, cx| {
            facts.refresh(reader, input.read(cx), true)
        });
        let source_target = facts
            .0
            .borrow()
            .selected
            .clone()
            .expect("source caret has an image");
        assert_eq!(source_target.url, captured.url);
        // Constructing the native source menu while its editor is updating may
        // use only the observed snapshot, never another read of EditorState.
        input.update(visual, |_, _| {
            let _ = facts.menu(NativeMenu::new());
        });
        input.update(visual, |input, cx| input.set_selected_range(0..0, cx));
        visual.run_until_parked();
        reader.read_with(visual, |reader, cx| {
            facts.refresh(reader, input.read(cx), true)
        });
        assert!(
            facts.0.borrow().selected.is_none(),
            "moving the caret outside the embed clears its image actions"
        );
        input.update(visual, |input, cx| {
            input.set_selected_range(offset..offset, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |reader, cx| {
            facts.refresh(reader, input.read(cx), true)
        });
        assert_eq!(
            facts.0.borrow().selected.as_ref().unwrap().url,
            captured.url,
            "returning to the embed restores its captured image, without a text edit"
        );
        input.update(visual, |input, cx| input.set_selected_range(0..0, cx));
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_live_preview(window, cx)
        });
        visual.run_until_parked();
        let image_bounds = visual
            .debug_bounds("image-action-surface")
            .expect("Live Preview keeps image actions");
        visual.simulate_mouse_down(
            image_bounds.center(),
            MouseButton::Right,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(
            image_bounds.center(),
            MouseButton::Right,
            Modifiers::default(),
        );
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| assert!(reader.file_menu.is_some()));
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx)
        });
        visual.run_until_parked();
        let current = reader.read_with(visual, |reader, _| {
            Target::captured(reader, captured.url.as_deref())
        });
        reader.update_in(visual, |reader, window, cx| {
            // Edit/Read invalidates the old image menu even in the same note.
            assert!(!captured.matches(reader));
            let before = reader.tree.cursor.clone();
            reader.image_command(
                &ImageCommand {
                    target: captured.clone(),
                    command: Command::Sidebar,
                },
                window,
                cx,
            );
            assert_eq!(reader.tree.cursor, before);
            // A menu opened from the current rendered image captures a fresh
            // generation, just as decorate() does for a real right-click.
            assert!(current.matches(reader));
            reader.image_command(
                &ImageCommand {
                    target: current.clone(),
                    command: Command::Sidebar,
                },
                window,
                cx,
            );
            assert_eq!(reader.tree.cursor.as_deref(), Some("image.png"));
            reader.open_note("other.md", None, window, cx);
        });
        visual.run_until_parked();
        visual.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into())));
        reader.update_in(visual, |reader, window, cx| {
            reader.image_command(
                &ImageCommand {
                    target: current,
                    command: Command::CopyPath,
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                "sentinel"
            )
        });
        assert_eq!(
            std::fs::read_to_string(root.join("note.md")).unwrap(),
            source
        );
    }
}
