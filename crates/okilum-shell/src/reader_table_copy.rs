//! Reader glue and integration tests for rendered Markdown table copy (#2025, #3238).
use super::*;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::text::TableSecondaryPress;
pub(crate) use okilum_shell_viewers::reader_table_copy::*;

/// Install the table menu on a Read-mode TextView. Live Preview is left alone:
/// a press there reveals the table's source in the editor.
pub(super) fn install(view: TextView, reader: Option<WeakEntity<Reader>>, live: bool) -> TextView {
    let Some(reader) = reader.filter(|_| !live) else {
        return view;
    };
    view.on_table_secondary_press(move |press, event, window, cx| {
        let Some(entity) = reader.upgrade() else {
            return;
        };
        // A link inside a cell keeps its own menu.
        if entity.read(cx).pointer_on_link() {
            return;
        }
        cx.stop_propagation();
        let press = press.clone();
        entity.update(cx, |reader, cx| {
            reader.table_menu(press, event.position, window, cx)
        });
    })
}

impl Reader {
    fn table_menu(
        &mut self,
        press: TableSecondaryPress,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = reader_read_menu::snapshot(self, cx);
        let reader = cx.entity().downgrade();
        let popup = PopupMenu::build(window, cx, move |mut menu, _, _| {
            for format in TableCopy::ALL {
                let press = press.clone();
                let available = format == TableCopy::Tsv || press.source().is_some();
                menu = menu.item(
                    PopupMenuItem::new(format.label())
                        .disabled(!available)
                        .on_click(move |_, _, cx| {
                            if let Some(text) = format.content(&press) {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        }),
                );
            }
            reader_read_menu::selection(menu.separator(), &reader, selection)
        });
        cx.subscribe(&popup, |reader, _, _: &DismissEvent, cx| {
            reader.file_menu = None;
            cx.notify();
        })
        .detach();
        popup.focus_handle(cx).focus(window, cx);
        self.file_menu = Some((popup, position));
        cx.notify();
    }
}
