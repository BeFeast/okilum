//! The areas of a lifecycle vault in the sidebar (#3723): the default there,
//! with the file tree one row away.
use super::*;
use okilum_core::records::areas::{locate, Areas};
use okilum_shell_kit::reader_areas_ui::{self as ui, Op};

impl Reader {
    fn has_areas(&self) -> bool {
        !self.single_file
            && self.project_navigation.active.is_none()
            && match self.vault.folders().layout() {
                Some(layout) => !layout.domains.is_empty(),
                // The window can paint before the descriptor was read.
                None => {
                    !self.vault.inventory_scanned
                        && self.vault.entries.is_empty()
                        && self.sidebar.areas.is_some()
                }
            }
    }

    pub(super) fn shows_areas(&self) -> bool {
        self.has_areas() && !self.sidebar.all_files() && !self.sidebar.files_revealed
    }

    /// The window painted before anything of the vault was read, so whether it
    /// has areas or a tree is not known yet: the sidebar stays blank.
    pub(super) fn sidebar_undecided(&self) -> bool {
        !self.single_file
            && self.project_navigation.active.is_none()
            && self.loading.as_ref().is_some_and(|load| load.active)
            && !self.vault.inventory_scanned
            && self.vault.entries.is_empty()
            && self.selected_file().is_empty()
            && !self.shows_areas()
    }

    /// Kept with the sidebar state, so the next start shows them at once.
    pub(super) fn publish_areas(&mut self, areas: Option<&Arc<Areas>>, cx: &mut Context<Self>) {
        if self.sidebar.areas.as_ref() != areas {
            self.sidebar.areas = areas.cloned();
            self.areas_first = None;
            self.save_sidebar(cx);
            cx.notify();
        }
    }

    fn areas_dispatch(&self, cx: &mut Context<Self>) -> ui::Dispatch {
        let reader = cx.entity().downgrade();
        std::rc::Rc::new(move |op, window, cx| {
            let _ = reader.update(cx, |this, cx| this.run_areas_op(op, window, cx));
        })
    }

    fn run_areas_op(&mut self, op: &Op, window: &mut Window, cx: &mut Context<Self>) {
        match op {
            Op::ToggleArea(id) => {
                let open = self.sidebar.open_area.as_deref() == Some(id.as_str());
                self.sidebar.open_area = (!open).then(|| id.clone());
                self.sidebar.all_topics = false;
            }
            Op::AllTopics => {
                self.sidebar.all_topics = !self.sidebar.all_topics;
                cx.notify();
                return;
            }
            Op::Open(path) => {
                let path = path.clone();
                self.open_note(&path, None, window, cx);
                return;
            }
            Op::Now => {
                self.set_left_mode(reader_sidebar::LeftMode::Now, window, cx);
                return;
            }
            Op::Inbox => {
                let inbox = self
                    .vault
                    .folders()
                    .layout()
                    .map(|layout| layout.roots.inbox.clone());
                if let Some(inbox) = inbox {
                    self.reveal_in_tree(&inbox, window, cx);
                }
                return;
            }
            Op::AllFiles => self.sidebar.choose_all_files(true),
            Op::Areas => self.sidebar.choose_all_files(false),
        }
        self.save_sidebar(cx);
        cx.notify();
    }

    pub(super) fn render_areas(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let folders = self.vault.folders().clone();
        let layout = folders.layout();
        let selected = self.selected_file().to_owned();
        let current = layout.and_then(|layout| locate(layout, &selected));
        // A note opened from anywhere opens its area once; closing it by hand
        // then holds until another note opens.
        if layout.is_some() && self.sidebar.area_followed != selected {
            if let Some((id, _)) = current {
                if self.sidebar.open_area.as_deref() != Some(id) {
                    self.sidebar.open_area = Some(id.to_owned());
                    self.sidebar.all_topics = false;
                }
            }
            self.sidebar.area_followed = selected.clone();
        }
        // Saved areas can be older than the descriptor.
        let saved = self
            .sidebar
            .areas
            .clone()
            .filter(|areas| layout.is_none_or(|layout| areas.matches(layout)));
        if let Some(layout) = layout {
            if saved.is_none()
                && !self
                    .areas_first
                    .as_ref()
                    .is_some_and(|(vault, _)| Arc::ptr_eq(vault, &self.vault))
            {
                let areas = Areas::from_inventory(layout, &self.vault);
                self.areas_first = Some((self.vault.clone(), areas));
            }
        }
        let Some(areas) = saved
            .as_deref()
            .or(self.areas_first.as_ref().map(|(_, areas)| areas))
        else {
            return div().into_any_element();
        };
        let dispatch = self.areas_dispatch(cx);
        ui::render(
            ui::AreasProps {
                areas,
                open: self.sidebar.open_area.as_deref(),
                all_topics: self.sidebar.all_topics,
                current,
                now: self.sidebar.now_enabled(),
                scroll: &self.areas_scroll,
                dispatch,
            },
            cx,
        )
    }

    pub(super) fn with_areas_footer(&self, tree: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        if !self.has_areas() {
            return tree;
        }
        let dispatch = self.areas_dispatch(cx);
        ui::with_return(tree, dispatch, cx)
    }
}
