use super::form_text::FormText;
use super::{DocId, DocState, PdfAppView};
use crate::tools::forms::{inspect, FormInspection, FormRequest};
use crate::tools::ToolId;
use gpui::{div, prelude::*, px, rgb, AnyElement, App, Context, Entity, Task};
use okilum_pdf::{FormField, FormFillOptions, FormValue, SecretString};
use secrecy::ExposeSecret;

pub(super) struct FormEditor {
    pub(super) doc_id: DocId,
    pub(super) flatten: bool,
    pub(super) confirmed: bool,
    state: FormState,
}

enum FormState {
    Loading(Task<()>),
    Failed(String),
    Ready {
        fields: Vec<FieldEditor>,
        signed: bool,
    },
}

struct FieldEditor {
    field: FormField,
    value: FormValue,
    text: Option<Entity<FormText>>,
    _change: Option<gpui::Subscription>,
}

impl FieldEditor {
    fn value(&self, cx: &App) -> FormValue {
        match (&self.text, &self.field.value) {
            (Some(text), FormValue::Text(_)) => FormValue::Text(text.read(cx).value.clone()),
            (Some(text), FormValue::Combo(_)) => {
                let value = &text.read(cx).value;
                FormValue::Combo((!value.is_empty()).then(|| value.clone()))
            }
            _ => self.value.clone(),
        }
    }

    fn select(&mut self, option: String, cx: &mut App) {
        match &mut self.value {
            FormValue::Radio(value) => *value = Some(option),
            FormValue::Combo(value) => {
                if let Some(text) = &self.text {
                    text.update(cx, |text, cx| text.set(option.clone(), cx));
                }
                *value = Some(option);
            }
            FormValue::List(values) => {
                if let Some(index) = values.iter().position(|value| *value == option) {
                    values.remove(index);
                } else {
                    if !self.field.multi_select {
                        values.clear();
                    }
                    values.push(option);
                    values.sort_by_key(|value| {
                        self.field.options.iter().position(|option| option == value)
                    });
                }
            }
            _ => {}
        }
    }
}

impl FormEditor {
    fn ready(inspection: FormInspection, cx: &mut Context<PdfAppView>) -> FormState {
        let fields = inspection
            .fields
            .into_iter()
            .map(|field| {
                let initial = match &field.value {
                    FormValue::Text(value) => Some(value.clone()),
                    FormValue::Combo(value) if field.editable_combo => {
                        Some(value.clone().unwrap_or_default())
                    }
                    _ => None,
                };
                let text = initial
                    .filter(|_| !field.read_only)
                    .map(|value| cx.new(|cx| FormText::new(value, field.multiline, cx)));
                let change = text
                    .as_ref()
                    .map(|text| cx.observe(text, |_, _, cx| cx.notify()));
                FieldEditor {
                    value: field.value.clone(),
                    field,
                    text,
                    _change: change,
                }
            })
            .collect();
        FormState::Ready {
            fields,
            signed: inspection.signed,
        }
    }

    pub(super) fn can_save(&self, cx: &App) -> bool {
        let FormState::Ready { fields, signed } = &self.state else {
            return false;
        };
        if self.flatten {
            !fields.is_empty() && (!signed || self.confirmed)
        } else {
            fields.iter().any(|f| f.changed(cx))
        }
    }

    pub(super) fn request(&self, cx: &App) -> Option<FormRequest> {
        let FormState::Ready { fields, signed } = &self.state else {
            return None;
        };
        if !self.can_save(cx) {
            return None;
        }
        Some(FormRequest {
            values: fields
                .iter()
                .filter(|f| f.changed(cx))
                .map(|f| (f.field.name.clone(), f.value(cx)))
                .collect(),
            options: FormFillOptions {
                flatten: self.flatten,
                allow_invalidate_signatures: *signed && self.flatten && self.confirmed,
            },
        })
    }
}

impl FieldEditor {
    fn changed(&self, cx: &App) -> bool {
        !self.field.read_only && self.value(cx) != self.field.value
    }
}

impl PdfAppView {
    pub(super) fn refresh_form_editor(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc.map(|i| &self.docs[i]).filter(|doc| {
            self.selected_tool == ToolId::FillForms && matches!(doc.state, DocState::Ready { .. })
        }) else {
            return;
        };
        let doc_id = doc.id;
        if self
            .form_editor
            .as_ref()
            .is_some_and(|form| form.doc_id == doc_id)
        {
            return;
        }
        let path = doc.path.clone();
        let password = doc
            .password
            .as_ref()
            .map(|pw| SecretString::from(pw.expose_secret()));
        let job = cx
            .background_executor()
            .spawn(async move { inspect(&path, password.as_ref()) });
        let task = cx.spawn(async move |this, cx| {
            let inspection = job.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(form) = view
                    .form_editor
                    .as_mut()
                    .filter(|form| form.doc_id == doc_id)
                {
                    form.state = match inspection {
                        Ok(inspection) => FormEditor::ready(inspection, cx),
                        Err(error) => FormState::Failed(error),
                    };
                    cx.notify();
                }
            });
        });
        self.form_editor = Some(FormEditor {
            doc_id,
            flatten: false,
            confirmed: false,
            state: FormState::Loading(task),
        });
    }

    pub(super) fn render_form_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let message = |text: String| {
            div()
                .text_xs()
                .text_color(rgb(0x57606a))
                .child(text)
                .into_any_element()
        };
        let Some(form) = &self.form_editor else {
            return message("Loading form fields…".into());
        };
        let (fields, signed) = match &form.state {
            FormState::Loading(_task) => return message("Loading form fields…".into()),
            FormState::Failed(error) => return message(error.clone()),
            FormState::Ready { fields, .. } if fields.is_empty() => {
                return message("This PDF has no AcroForm fields.".into());
            }
            FormState::Ready { fields, signed } => (fields, *signed),
        };
        let mut controls = div().flex().flex_col().gap(px(8.)).child(
            choice("flatten", "Flatten form", form.flatten).on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(form) = &mut this.form_editor {
                        form.flatten = !form.flatten;
                        form.confirmed = false;
                        cx.notify();
                    }
                },
            )),
        );
        if form.flatten && signed {
            controls = controls
                .child(message(
                    "Flattening invalidates digital signatures in the output copy.".into(),
                ))
                .child(
                    choice(
                        "confirm-flatten",
                        "I confirm signature invalidation",
                        form.confirmed,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(form) = &mut this.form_editor {
                            form.confirmed = !form.confirmed;
                            cx.notify();
                        }
                    })),
                );
        }
        let mut list = div()
            .id("form-fields")
            .max_h(px(246.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(10.));
        for (index, entry) in fields.iter().enumerate() {
            let field = &entry.field;
            let value = entry.value(cx);
            let mut row = div().flex().flex_col().flex_shrink_0().gap(px(4.)).child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(field.name.clone()),
            );
            if field.read_only {
                row = row.child(message(format!("Read only · {}", display_value(&value))));
            } else {
                if let Some(text) = &entry.text {
                    row = row.child(text.clone());
                }
                if let FormValue::Checkbox(checked) = value {
                    row = row.child(
                        choice(
                            ("form-checkbox", index),
                            if checked { "Checked" } else { "Unchecked" },
                            checked,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_form_field(index, cx, |entry, _| {
                                if let FormValue::Checkbox(checked) = &mut entry.value {
                                    *checked = !*checked;
                                }
                            });
                        })),
                    );
                }
                for (option_index, option) in field.options.iter().enumerate() {
                    let selected = match &value {
                        FormValue::Radio(value) | FormValue::Combo(value) => {
                            value.as_ref() == Some(option)
                        }
                        FormValue::List(values) => values.contains(option),
                        _ => false,
                    };
                    let option = option.clone();
                    row = row.child(
                        choice(
                            format!("form-choice-{index}-{option_index}"),
                            option.clone(),
                            selected,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_form_field(index, cx, |entry, cx| {
                                entry.select(option.clone(), cx)
                            });
                        })),
                    );
                }
                if value == FormValue::None {
                    row = row.child(message("This field cannot be edited.".into()));
                }
            }
            list = list.child(row);
        }
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_xs()
            .text_color(rgb(0x1f2328))
            .child(list)
            .child(controls)
            .into_any_element()
    }

    fn edit_form_field(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut FieldEditor, &mut App),
    ) {
        if let Some(FormEditor {
            state: FormState::Ready { fields, .. },
            ..
        }) = &mut self.form_editor
        {
            edit(&mut fields[index], cx);
            cx.notify();
        }
    }
}

fn choice(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px(px(8.))
        .py(px(4.))
        .rounded(px(4.))
        .border_1()
        .border_color(if selected {
            rgb(0x2563eb)
        } else {
            rgb(0xd0d7de)
        })
        .bg(if selected {
            rgb(0xeef4ff)
        } else {
            rgb(0xf8f9fb)
        })
        .cursor_pointer()
        .child(label.into())
}

fn display_value(value: &FormValue) -> String {
    match value {
        FormValue::Text(value) => value.clone(),
        FormValue::Checkbox(true) => "Checked".into(),
        FormValue::Checkbox(false) => "Unchecked".into(),
        FormValue::Radio(value) | FormValue::Combo(value) => value.clone().unwrap_or_default(),
        FormValue::List(values) => values.join(", "),
        FormValue::None => String::new(),
    }
}
