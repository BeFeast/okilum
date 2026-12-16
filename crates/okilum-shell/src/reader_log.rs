//! App-level `Reader` glue and Reader-integration tests for `okilum_shell_logs::reader_log`
//! (#3239, epic #3241). The standalone log viewer and remote/virtual log sources
//! live in `crates/okilum-shell-logs`.
use super::*;
pub(crate) use okilum_shell_logs::reader_log::{
    bind_keys, chrome, http, remote, ClearLogFilters, CopyRawLine, ExtendNextRecord,
    ExtendPreviousRecord, FocusLogFilter, InvestigationBack, LogDocument, LogView, NextMark,
    OpenLogColumns, OpenLogExport, OpenLogFiles, OpenLogLevels, OpenLogSavedViews,
    OpenLogTimeRange, PreviousMark, SelectNextRecord, SelectPreviousRecord, ToggleLogFollow,
    ToggleLogQuery, ToggleMark,
};

// Five Logs Reader tests stay in the app's unit-test harness; the rest run
// from tests/reader_log.rs.
#[cfg(test)]
mod tests;

/// Entry points for the Reader log integration harness (epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

pub(crate) mod virtual_sources {
    pub(crate) use okilum_shell_logs::reader_log::virtual_sources::*;
}

impl Reader {
    /// Shows an already indexed log as the quick viewer's selection.
    pub(crate) fn mount_log(
        &mut self,
        document: LogDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel = document.rel.clone();
        let mut preview = match reader_files::FilePreview::load(&self.vault_root, &rel) {
            Ok(preview) => preview,
            Err(error) => {
                reader_toast::error(format!("Cannot show this log: {error:#}"), window, cx);
                return;
            }
        };
        let filters = self
            .pane
            .file_preview
            .as_ref()
            .filter(|previous| previous.path == document.file.path())
            .and_then(|previous| previous.log.as_ref())
            .map(|previous| previous.read(cx).filter_view_state());
        let view = cx.new(|cx| {
            let mut view = LogView::ready(document, window, cx).without_header();
            if let Some(filters) = filters {
                view.restore_filter_view(filters, window, cx);
            }
            view
        });
        view.read(cx).focus_handle().clone().focus(window, cx);
        preview.log = Some(view);
        self.pane.file_preview = Some(preview);
        self.pane.navigation.history = vec![rel.clone()];
        self.pane.navigation.history_positions = vec![ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        }];
        self.pane.navigation.history_ix = 0;
        self.pane.find_open = false;
        self.link_notice = None;
        self.show_window_title(Some(rel.to_string()), window, cx);
        self.record_usable_document(cx);
        cx.notify();
    }

    /// The header is a sibling of LogView. Preserve user bindings from its
    /// focus chain too, without handling a command twice after LogView did.
    #[inline(never)]
    fn log_header_command(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        invoke: impl FnOnce(&mut LogView, &mut Window, &mut Context<LogView>),
    ) {
        let Some(view) = self
            .pane
            .file_preview
            .as_ref()
            .and_then(|preview| preview.log.clone())
        else {
            return;
        };
        if !view.read(cx).focus.contains_focused(window, cx) {
            view.update(cx, |view, cx| invoke(view, window, cx));
        }
    }

    pub(crate) fn render_log_preview(
        &self,
        view: &Entity<LogView>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("reader-log-preview")
            .key_context("ReaderFile")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|reader, _: &FocusLogFilter, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.focus_filter(window, cx)
                })
            }))
            .on_action(cx.listener(|reader, _: &CopyRawLine, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| view.copy_raw(window, cx))
            }))
            .on_action(cx.listener(|reader, _: &ToggleLogQuery, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.toggle_query(window, cx)
                })
            }))
            .on_action(cx.listener(|reader, _: &ToggleLogFollow, window, cx| {
                reader.log_header_command(window, cx, |view, _, cx| view.toggle_follow(cx))
            }))
            .on_action(cx.listener(|reader, _: &ClearLogFilters, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.clear_filters(window, cx)
                })
            }))
            .on_action(cx.listener(|reader, _: &OpenLogLevels, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.show_menu(chrome::MenuKind::Level, window, cx)
                })
            }))
            .on_action(cx.listener(|reader, _: &OpenLogTimeRange, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.show_menu(chrome::MenuKind::Time, window, cx)
                })
            }))
            .on_action(cx.listener(|reader, _: &OpenLogSavedViews, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.show_menu(chrome::MenuKind::Saved, window, cx)
                })
            }))
            .on_action(cx.listener(|reader, _: &OpenLogColumns, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.show_menu(chrome::MenuKind::Columns, window, cx)
                })
            }))
            .on_action(cx.listener(|reader, _: &OpenLogExport, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.show_menu(chrome::MenuKind::Export, window, cx)
                })
            }))
            .on_action(cx.listener(|reader, _: &OpenLogFiles, window, cx| {
                reader.log_header_command(window, cx, |view, window, cx| {
                    view.show_menu(chrome::MenuKind::Files, window, cx)
                })
            }))
            .size_full()
            .min_h_0()
            .child(self.render_file_header_viewport(window, cx))
            .child(view.clone())
            .into_any_element()
    }
}
