//! First text is independent of full-file parsing and formatted snapshots.
use super::*;

impl CodePreview {
    pub fn load_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.raw_requested {
            return;
        }
        self.raw_requested = true;
        self.state = State::Loading;
        let started = self.opened_at;
        let path = self.path.clone();
        let table_path = path.clone();
        let root = self.root.clone();
        let association = self.association.take();
        let task = cx.background_executor().spawn(async move {
            let association =
                association.unwrap_or_else(|| okilum_core::json_schema::associate(&root, &path));
            let loaded = (|| {
                let bytes = std::fs::metadata(&path)?.len();
                if bytes > MAX_BYTES {
                    return anyhow::Ok(Loaded::TooLarge(bytes));
                }
                use std::io::Read as _;
                let mut bytes = Vec::new();
                std::fs::File::open(&path)?
                    .take(MAX_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_BYTES {
                    return Ok(Loaded::TooLarge(bytes.len() as u64));
                }
                Ok(match okilum_core::text_encoding::decode(&bytes) {
                    Ok((text, encoding)) => Loaded::Text(text.into_owned(), encoding),
                    Err(error) => Loaded::Unsupported(error),
                })
            })();
            (loaded, association)
        });
        crate::source_presentation::code_languages::install();
        // Each selection owns its own entity; a late read cannot reach a newer one.
        cx.spawn_in(window, async move |this, cx| {
            let (result, association) = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.json_routed = association.as_ref().is_ok_and(|a| a.json);
                this.association = Some(association);
                let json = this.json_routed || is_json(&this.rel);
                let language = this.source_language();
                this.state = match result {
                    Ok(Loaded::Text(text, encoding)) => {
                        this.source_bytes = Some(text.len());
                        this.encoding_reason = if encoding.read_only() {
                            Some(okilum_core::text_encoding::UTF16_READ_ONLY.into())
                        } else {
                            xml_encoding_refusal(&this.rel, &text)
                        };
                        let range = document::first_page(&text);
                        this.paged = range.end < text.len();
                        this.find.update(cx, |find, cx| {
                            find.set_placeholder(
                                if this.paged || text.len() > EDIT_BYTES {
                                    "Find in whole file"
                                } else {
                                    "Find"
                                },
                                window,
                                cx,
                            )
                        });
                        let input = cx.new(|cx| editor(language, &text[range], window, cx));
                        this.document_revision += 1;
                        this.applied_page = Some((this.document_revision, 0));
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            this.first_content_ms = Some(started.elapsed().as_millis());
                        }
                        timing(&input, started, cx);
                        this.watch_provisional(&input, cx);
                        this.editor_find = Some(cx.new(|cx| {
                            reader_find_field::editor::EditorTarget::with_query(
                                input.clone(),
                                this.find.clone(),
                                this.case_sensitive.clone(),
                                cx,
                            )
                        }));
                        // Text is available before any full-file parse/index or
                        // formatted snapshot. Those run on subsequent workers.
                        this.prepare_loaded(text, table_path.clone(), json, window, cx);
                        State::Content(input)
                    }
                    Ok(Loaded::TooLarge(bytes)) => {
                        if reader_delimited::eligible(&this.rel) {
                            this.source_bytes = usize::try_from(bytes).ok();
                        }
                        State::Message(format!(
                            "Too large to preview. {}, the limit is 64 MB.",
                            view::size(bytes as usize)
                        ))
                    }
                    Ok(Loaded::Unsupported(error)) => State::Message(error.to_string()),
                    Err(_) => State::Message("This file could not be read.".into()),
                };
                this.admit_table_when_raw_unavailable(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn attach_table(
        &mut self,
        table: Entity<reader_delimited::TablePreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._table_subscription =
            Some(cx.observe_in(&table, window, |this, table, window, cx| {
                let (bytes, failure) = {
                    let table = table.read(cx);
                    (
                        table.bytes().and_then(|n| usize::try_from(n).ok()),
                        table.failure().map(str::to_owned),
                    )
                };
                if reader_delimited::eligible(&this.rel) && this.source_bytes != bytes {
                    this.source_bytes = bytes;
                    cx.notify();
                }
                if this.table_failure != failure {
                    this.table_failure = failure;
                    cx.notify();
                }
                if this.table_failure.is_some() && this.view == View::Table {
                    this.apply_view(View::Raw, window, cx);
                    cx.notify();
                }
                this.admit_table_when_raw_unavailable(window, cx);
            }));
        if self.view != View::Table || !self.read_active {
            // Opened in Raw (remembered) or behind the editor: no scans yet.
            table.update(cx, |table, _| table.suspend_work());
        }
        self.table = Some(table);
    }

    /// A remembered Raw cannot apply to a CSV/TSV over the 64 MB text budget:
    /// show its bounded table instead. Worker completion never writes the
    /// per-type memory, so the remembered choice stays Raw for the next file.
    pub fn admit_table_when_raw_unavailable(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if reader_delimited::eligible(&self.rel)
            && self.view == View::Raw
            && self.table.is_some()
            && self.table_failure.is_none()
            && !self.availability(View::Raw).available()
        {
            self.apply_view(View::Table, window, cx);
            cx.notify();
        }
    }

    /// Observe only the provisional editor. Never forward Input notifications:
    /// blinking/highlighting must not invalidate cached Reader side panels.
    pub fn watch_provisional(&mut self, input: &Entity<EditorState>, cx: &mut Context<Self>) {
        let state = input.read(cx);
        let initial = (
            state.selected_range(),
            state.scroll_offset(),
            state.search_activation_revision(),
        );
        self.provisional_subscription = Some(cx.observe(input, move |this, input, cx| {
            let state = input.read(cx);
            if (
                state.selected_range(),
                state.scroll_offset(),
                state.search_activation_revision(),
            ) != initial
            {
                this.provisional_interacted.set(true);
            }
        }));
    }

    pub fn initial_view_timing(&self) {
        if std::env::var("OKILUM_CODE_TIMING").as_deref() == Ok("1") {
            diagnostic_error!(
                "code_preview initial_view_ready_ms={} view={:?}",
                self.opened_at.elapsed().as_millis(),
                self.view
            );
        }
    }

    pub fn finish_automatic_view(&mut self) {
        self.automatic_view = false;
        self.provisional_subscription = None;
    }

    pub fn prepare_loaded(
        &mut self,
        text: String,
        table_path: PathBuf,
        json: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = self.source_language();
        let revision = self.document_revision;
        #[cfg(any(test, feature = "test-support"))]
        let gate = self.preparation_gate.take();
        let task = cx.background_executor().spawn(async move {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            let raw = Arc::new(Document::for_file(text, language, json));
            let refusal = if json && raw.invalid.is_none() {
                okilum_core::json_view::formatting_bound(
                    &raw.text,
                    okilum_core::json_view::MAX_VIEW_BYTES,
                    &|| false,
                )
                .err()
                .map(Err)
            } else {
                None
            };
            (raw, refusal)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (raw, refusal) = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.document_revision != revision {
                    return;
                }
                if json
                    && this.encoding_reason.is_none()
                    && raw.semantic
                    && raw
                        .text
                        .trim_start_matches('\u{feff}')
                        .trim_start()
                        .starts_with('[')
                {
                    let table = cx.new(|cx| {
                        reader_delimited::TablePreview::new_json(table_path, window, cx)
                            .without_header()
                    });
                    this.attach_table(table, window, cx);
                }
                if json {
                    this.json = Some(JsonText {
                        raw: raw.clone(),
                        pretty: refusal,
                        formatting: false,
                        requested: View::Raw,
                    });
                }
                this.structure.reset(&raw);
                this.raw_document = Some(raw.clone());
                this.document = Some(raw);
                if json {
                    this.load_schema(false, window, cx);
                }
                if !this.read_active {
                    return;
                }
                if let Some(input) = this.input() {
                    this.apply_diagnostics(&input, cx);
                }
                if this.automatic_view && !this.provisional_interacted.get() {
                    this.apply_view(this.first_view(cx), window, cx);
                    // Only repair focus if the default actually unmounted its
                    // Input. A user mouse/selection/scroll/Find keeps Raw.
                    if matches!(this.view, View::Tree | View::Table)
                        && this
                            .input()
                            .is_some_and(|input| input.focus_handle(cx).is_focused(window))
                    {
                        this.focus.focus(window, cx);
                    }
                }
                if !this.json.as_ref().is_some_and(|json| json.formatting) {
                    this.initial_view_timing();
                    this.finish_automatic_view();
                }
                this.search(window, cx);
                this.restore_loaded_presentation(window, cx);
                cx.notify();
            });
        })
        .detach();
    }
}
