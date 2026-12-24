//! AcroForm inspection, filling and flattening (#3375, PDF tool slice S5).
//!
//! All PDFium work runs synchronously on the process-wide engine thread using
//! the zeroizing password loader. Filling drives PDFium's interactive form-fill
//! environment (`FORM_SetFocusedAnnot`, `FORM_ReplaceSelection`,
//! `FORM_SetIndexSelected`, `FORM_ForceToKillFocus`) so PDFium updates both
//! `/V` and the widget appearance streams (`/AP /N`), making filled values
//! visible to independent readers such as `hayro` and `lopdf`.
//!
//! File writes go exclusively through the S2 safe output writer
//! ([`crate::output::write_output`]) using create-only [`OutputTarget::NextTo`].

use crate::doc::OpenError;
use crate::engine::{with_engine, Engine};
use crate::output::{
    check_cancel, write_output, OutputCheck, OutputError, OutputTarget, PublishedOutput,
};
use crate::save::{save_as_copy, FPDF_INCREMENTAL};
use crate::signatures::{signature_status, SignatureStatus};
use pdfium_render::prelude::{
    PdfDocument, PdfiumLibraryBindings, FPDF_ANNOTATION, FPDF_BITMAP, FPDF_DOCUMENT,
    FPDF_FORMFILLINFO, FPDF_FORMHANDLE, FPDF_PAGE, FPDF_WCHAR, FS_RECTF,
};
use secrecy::{ExposeSecret, SecretString};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_int, c_ulong};
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::AtomicBool;

// PDFium constants mirrored from `fpdf_formfill.h`, `fpdf_annot.h`,
// `fpdf_flatten.h`, and ISO 32000-1 Table 221/226/228/231.
const FORMTYPE_ACROFORM: c_int = 1;
const FORMTYPE_XFA_FULL: c_int = 2;
const FORMTYPE_XFA_FOREGROUND: c_int = 3;

const FPDF_ANNOT_WIDGET: c_int = 20;

const FPDF_FORMFIELD_PUSHBUTTON: c_int = 1;
const FPDF_FORMFIELD_CHECKBOX: c_int = 2;
const FPDF_FORMFIELD_RADIOBUTTON: c_int = 3;
const FPDF_FORMFIELD_COMBOBOX: c_int = 4;
const FPDF_FORMFIELD_LISTBOX: c_int = 5;
const FPDF_FORMFIELD_TEXTFIELD: c_int = 6;
const FPDF_FORMFIELD_SIGNATURE: c_int = 7;

const FF_READ_ONLY: u32 = 1 << 0;
const FF_MULTILINE: u32 = 1 << 12;
const FF_NO_TOGGLE_TO_OFF: u32 = 1 << 14;
const FF_EDIT: u32 = 1 << 18;
const FF_MULTISELECT: u32 = 1 << 21;

const FLAT_PRINT: c_int = 1;
const FLATTEN_FAIL: c_int = 0;
const FWL_VKEY_SPACE: c_int = 0x20;

/// Kind of an AcroForm field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormFieldKind {
    Text,
    Checkbox,
    Radio,
    Combo,
    List,
    PushButton,
    Signature,
    Unknown,
}

/// Value of an AcroForm field, used for both inspection and filling.
///
/// ## Choice fields (`/Opt` display labels vs. export values)
///
/// For [`FormFieldKind::Combo`] and [`FormFieldKind::List`], this API always
/// exposes and accepts **display labels** (matching PDFium's
/// `FPDFAnnot_GetOptionLabel`). When a PDF defines `/Opt` with
/// `[export_value display_label]` pairs (ISO 32000-1 Table 231), selecting a
/// display label writes the corresponding **export value** into the PDF's `/V`
/// entry while [`list_form_fields`] continues to report the display label.
///
/// For [`FormFieldKind::Radio`], values and [`FormField::options`] use the
/// widget's on-state export value (e.g. `"red"`, `"blue"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormValue {
    Text(String),
    Checkbox(bool),
    /// On-state export value of the selected radio widget, or `None` if all off.
    Radio(Option<String>),
    /// Display label of the selected option (or custom text for editable combo boxes).
    Combo(Option<String>),
    /// Display labels of selected options. Readback verification is independent
    /// of input order; [`list_form_fields`] returns selections in option order.
    List(Vec<String>),
    None,
}

/// Metadata and current value for one logical AcroForm field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormField {
    pub name: String,
    pub kind: FormFieldKind,
    pub value: FormValue,
    /// Available choices: display labels for [`FormFieldKind::Combo`] and
    /// [`FormFieldKind::List`], or on-state export values for
    /// [`FormFieldKind::Radio`].
    pub options: Vec<String>,
    pub read_only: bool,
    pub multiline: bool,
    pub multi_select: bool,
    /// Whether a combo box accepts values outside its option list.
    pub editable_combo: bool,
    pub pages: Vec<usize>,
}

/// Options controlling [`fill_form`] and [`fill_form_to_file`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FormFillOptions {
    /// Flatten all pages after filling so widgets are removed and their
    /// appearances become static page content.
    pub flatten: bool,
    /// Allow a non-incremental rewrite (such as flattening) that invalidates
    /// existing digital signatures in the output copy.
    ///
    /// Defaults to `false`: non-incremental operations on a signed PDF return
    /// [`FormError::SignedDocument`] so callers can warn the user first.
    /// Filling without flattening saves incrementally and preserves the
    /// original signed bytes as a prefix.
    /// Read-only DocMDP certification refuses changes regardless of this option.
    pub allow_invalidate_signatures: bool,
}

/// Form features that are explicitly not supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedFormFeature {
    Xfa,
    SecurityHandler,
}

/// Errors returned by form inspection, filling and flattening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormError {
    NeedsPassword,
    WrongPassword,
    Unreadable,
    Unsupported(UnsupportedFormFeature),
    PermissionDenied,
    SignedDocument,
    EmptyFillRequest,
    FieldNotFound(String),
    FieldReadOnly(String),
    InvalidValue {
        field: String,
        reason: String,
    },
    ValueMismatch {
        field: String,
        expected: FormValue,
        actual: FormValue,
    },
    FlattenFailed(String),
    SaveFailed(String),
    Engine,
}

impl std::fmt::Display for FormError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsPassword => f.write_str("PDF requires a password"),
            Self::WrongPassword => f.write_str("incorrect PDF password"),
            Self::Unreadable => f.write_str("PDF could not be read"),
            Self::Unsupported(UnsupportedFormFeature::Xfa) => {
                f.write_str("XFA forms are not supported")
            }
            Self::Unsupported(UnsupportedFormFeature::SecurityHandler) => {
                f.write_str("PDF uses an unsupported security handler")
            }
            Self::PermissionDenied => f.write_str("PDF permissions forbid modifying forms"),
            Self::SignedDocument => f.write_str(
                "The requested changes would invalidate a PDF signature or certification",
            ),
            Self::EmptyFillRequest => {
                f.write_str("form fill request has no field values and flattening is disabled")
            }
            Self::FieldNotFound(name) => write!(f, "form field not found: {name}"),
            Self::FieldReadOnly(name) => write!(f, "form field is read-only: {name}"),
            Self::InvalidValue { field, reason } => {
                write!(f, "invalid value for form field {field:?}: {reason}")
            }
            Self::ValueMismatch {
                field,
                expected,
                actual,
            } => write!(
                f,
                "form field {field:?} read back as {actual:?}, expected {expected:?}"
            ),
            Self::FlattenFailed(reason) => write!(f, "failed to flatten form: {reason}"),
            Self::SaveFailed(reason) => write!(f, "failed to save form PDF: {reason}"),
            Self::Engine => f.write_str("PDFium engine is unavailable"),
        }
    }
}

impl std::error::Error for FormError {}

impl From<OpenError> for FormError {
    fn from(error: OpenError) -> Self {
        match error {
            OpenError::NeedsPassword => Self::NeedsPassword,
            OpenError::WrongPassword => Self::WrongPassword,
            OpenError::Unreadable => Self::Unreadable,
            OpenError::Unsupported => Self::Unsupported(UnsupportedFormFeature::SecurityHandler),
        }
    }
}

/// Errors returned by file-writing form operations.
#[derive(Debug)]
pub enum FormWriteError {
    Form(FormError),
    Output(OutputError),
}

impl std::fmt::Display for FormWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Form(err) => write!(f, "{err}"),
            Self::Output(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for FormWriteError {}

impl From<FormError> for FormWriteError {
    fn from(value: FormError) -> Self {
        Self::Form(value)
    }
}

impl From<OutputError> for FormWriteError {
    fn from(value: OutputError) -> Self {
        Self::Output(value)
    }
}

struct RawDoc<'a> {
    handle: FPDF_DOCUMENT,
    api: &'a dyn PdfiumLibraryBindings,
    has_nonempty_password: bool,
    // Owns `handle` and closes it on drop, while `_bytes` is still borrowed.
    _document: PdfDocument<'static>,
    _bytes: &'a [u8],
}

impl<'a> RawDoc<'a> {
    fn open(
        engine: &'a Engine,
        bytes: &'a [u8],
        password: Option<&SecretString>,
    ) -> Result<Self, OpenError> {
        // SAFETY: `_bytes` keeps the buffer borrowed for as long as the document lives.
        let (document, has_nonempty_password) = unsafe { engine.load_document(bytes, password) }?;
        let api = engine.bindings();
        Ok(Self {
            handle: api.get_handle_from_document(&document),
            api,
            has_nonempty_password,
            _document: document,
            _bytes: bytes,
        })
    }
}

struct FormEnv<'a> {
    handle: FPDF_FORMHANDLE,
    _info: Box<FPDF_FORMFILLINFO>,
    api: &'a dyn PdfiumLibraryBindings,
}

impl<'a> FormEnv<'a> {
    fn new(handle: FPDF_DOCUMENT, api: &'a dyn PdfiumLibraryBindings) -> Result<Self, FormError> {
        let mut info: Box<FPDF_FORMFILLINFO> = Box::new(unsafe { std::mem::zeroed() });
        info.version = 1;
        let handle = unsafe { api.FPDFDOC_InitFormFillEnvironment(handle, info.as_mut()) };
        if handle.is_null() {
            return Err(FormError::Engine);
        }
        let subtypes = [FPDF_ANNOT_WIDGET];
        unsafe {
            api.FPDFAnnot_SetFocusableSubtypes(handle, subtypes.as_ptr(), subtypes.len());
        }
        Ok(Self {
            handle,
            _info: info,
            api,
        })
    }
}

impl Drop for FormEnv<'_> {
    fn drop(&mut self) {
        unsafe {
            self.api.FORM_ForceToKillFocus(self.handle);
            self.api.FPDFDOC_ExitFormFillEnvironment(self.handle);
        }
    }
}

/// Draw AcroForm widget appearances on an already rendered viewer page.
pub(crate) fn draw_widgets(
    api: &dyn PdfiumLibraryBindings,
    doc: FPDF_DOCUMENT,
    page: FPDF_PAGE,
    bitmap: FPDF_BITMAP,
    width: c_int,
    height: c_int,
) {
    if unsafe { api.FPDF_GetFormType(doc) } != FORMTYPE_ACROFORM {
        return;
    }
    if let Ok(form) = FormEnv::new(doc, api) {
        // The page and bitmap are still open on this engine thread. Close
        // PDFium's form page view before either can be released.
        unsafe {
            api.FORM_OnAfterLoadPage(page, form.handle);
            api.FPDF_FFLDraw(form.handle, bitmap, page, 0, 0, width, height, 0, 0);
            api.FORM_OnBeforeClosePage(page, form.handle);
        }
    }
}

struct FormPage<'a> {
    handle: FPDF_PAGE,
    form: Option<FPDF_FORMHANDLE>,
    api: &'a dyn PdfiumLibraryBindings,
}

impl<'a> FormPage<'a> {
    fn open(doc: &RawDoc<'a>, page_index: c_int, form: Option<&FormEnv<'a>>) -> Option<Self> {
        let handle = unsafe { doc.api.FPDF_LoadPage(doc.handle, page_index) };
        if handle.is_null() {
            return None;
        }
        let form_handle = form.map(|f| f.handle);
        if let Some(fh) = form_handle {
            unsafe { doc.api.FORM_OnAfterLoadPage(handle, fh) };
        }
        Some(Self {
            handle,
            form: form_handle,
            api: doc.api,
        })
    }
}

impl Drop for FormPage<'_> {
    fn drop(&mut self) {
        if let Some(fh) = self.form {
            unsafe {
                self.api.FORM_ForceToKillFocus(fh);
                self.api.FORM_OnBeforeClosePage(self.handle, fh);
            }
        }
        unsafe { self.api.FPDF_ClosePage(self.handle) };
    }
}

struct Annot<'a> {
    handle: FPDF_ANNOTATION,
    api: &'a dyn PdfiumLibraryBindings,
}

impl<'a> Annot<'a> {
    fn get(page: &FormPage<'a>, index: c_int) -> Option<Self> {
        let handle = unsafe { page.api.FPDFPage_GetAnnot(page.handle, index) };
        (!handle.is_null()).then_some(Self {
            handle,
            api: page.api,
        })
    }
}

impl Drop for Annot<'_> {
    fn drop(&mut self) {
        unsafe { self.api.FPDFPage_CloseAnnot(self.handle) };
    }
}

fn save_document(doc: &RawDoc<'_>, flags: u32) -> Result<Vec<u8>, FormError> {
    let bytes = save_as_copy(doc.api, doc.handle, flags)
        .ok_or_else(|| FormError::SaveFailed("PDFium FPDF_SaveAsCopy returned failure".into()))?;
    if bytes.is_empty() {
        return Err(FormError::SaveFailed(
            "PDFium FPDF_SaveAsCopy returned empty output".into(),
        ));
    }
    Ok(bytes)
}

fn read_utf16_field(call: impl Fn(*mut FPDF_WCHAR, c_ulong) -> c_ulong) -> String {
    let needed = call(null_mut(), 0) as usize;
    if needed <= 2 {
        return String::new();
    }
    let mut buf = vec![0u16; needed.div_ceil(2)];
    let written = call(buf.as_mut_ptr(), needed as c_ulong) as usize;
    let units = (written / 2).min(buf.len());
    let slice = &buf[..units];
    let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
    String::from_utf16_lossy(trimmed)
}

fn to_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn field_kind_from_raw(raw: c_int) -> FormFieldKind {
    match raw {
        FPDF_FORMFIELD_TEXTFIELD => FormFieldKind::Text,
        FPDF_FORMFIELD_CHECKBOX => FormFieldKind::Checkbox,
        FPDF_FORMFIELD_RADIOBUTTON => FormFieldKind::Radio,
        FPDF_FORMFIELD_COMBOBOX => FormFieldKind::Combo,
        FPDF_FORMFIELD_LISTBOX => FormFieldKind::List,
        FPDF_FORMFIELD_PUSHBUTTON => FormFieldKind::PushButton,
        FPDF_FORMFIELD_SIGNATURE => FormFieldKind::Signature,
        _ => FormFieldKind::Unknown,
    }
}

fn reject_if_xfa(doc: &RawDoc<'_>) -> Result<(), FormError> {
    let form_type = unsafe { doc.api.FPDF_GetFormType(doc.handle) };
    if form_type == FORMTYPE_XFA_FULL || form_type == FORMTYPE_XFA_FOREGROUND {
        return Err(FormError::Unsupported(UnsupportedFormFeature::Xfa));
    }
    Ok(())
}

fn check_permissions(
    doc: &RawDoc<'_>,
    has_nonempty_password: bool,
    filling: bool,
    flattening: bool,
) -> Result<(), FormError> {
    let revision = unsafe { doc.api.FPDF_GetSecurityHandlerRevision(doc.handle) };
    if revision < 0 {
        return Ok(());
    }
    let bits = unsafe {
        if has_nonempty_password {
            doc.api.FPDF_GetDocPermissions(doc.handle)
        } else {
            doc.api.FPDF_GetDocUserPermissions(doc.handle)
        }
    };
    let can_modify = bits & (1 << 3) != 0;
    let can_fill = can_modify || (bits & (1 << 5) != 0) || (bits & (1 << 8) != 0);
    if filling && !can_fill {
        return Err(FormError::PermissionDenied);
    }
    if flattening && !can_modify {
        return Err(FormError::PermissionDenied);
    }
    Ok(())
}

struct FieldRecord {
    field: FormField,
    flags: u32,
}

fn radio_state_fallback(doc: &RawDoc<'_>, form: &FormEnv<'_>, annot: &Annot<'_>) -> Option<String> {
    [
        read_utf16_field(|buf, len| unsafe {
            doc.api
                .FPDFAnnot_GetFormFieldValue(form.handle, annot.handle, buf, len)
        }),
        read_utf16_field(|buf, len| unsafe {
            doc.api
                .FPDFAnnot_GetStringValue(annot.handle, "AS", buf, len)
        }),
    ]
    .into_iter()
    .find(|candidate| !candidate.is_empty() && candidate != "Off")
}

fn collect_fields(doc: &RawDoc<'_>, form: &FormEnv<'_>) -> Result<Vec<FieldRecord>, FormError> {
    let page_count = unsafe { doc.api.FPDF_GetPageCount(doc.handle) };
    if page_count <= 0 {
        return Err(FormError::Unreadable);
    }

    let mut order: Vec<String> = Vec::new();
    let mut records: BTreeMap<String, FieldRecord> = BTreeMap::new();

    for page_index in 0..page_count {
        let Some(page) = FormPage::open(doc, page_index, Some(form)) else {
            return Err(FormError::Unreadable);
        };
        let annot_count = unsafe { doc.api.FPDFPage_GetAnnotCount(page.handle) };
        for annot_index in 0..annot_count {
            let Some(annot) = Annot::get(&page, annot_index) else {
                continue;
            };
            let subtype = unsafe { doc.api.FPDFAnnot_GetSubtype(annot.handle) };
            if subtype != FPDF_ANNOT_WIDGET {
                continue;
            }
            let name = read_utf16_field(|buf, len| unsafe {
                doc.api
                    .FPDFAnnot_GetFormFieldName(form.handle, annot.handle, buf, len)
            });
            if name.is_empty() {
                continue;
            }
            let raw_type = unsafe {
                doc.api
                    .FPDFAnnot_GetFormFieldType(form.handle, annot.handle)
            };
            let kind = field_kind_from_raw(raw_type);
            let flags = unsafe {
                doc.api
                    .FPDFAnnot_GetFormFieldFlags(form.handle, annot.handle)
            } as u32;
            let page_u = page_index as usize;

            if let Some(existing) = records.get_mut(&name) {
                if !existing.field.pages.contains(&page_u) {
                    existing.field.pages.push(page_u);
                }
                if kind == FormFieldKind::Radio {
                    let export = read_utf16_field(|buf, len| unsafe {
                        doc.api.FPDFAnnot_GetFormFieldExportValue(
                            form.handle,
                            annot.handle,
                            buf,
                            len,
                        )
                    });
                    if !export.is_empty() && !existing.field.options.contains(&export) {
                        existing.field.options.push(export.clone());
                    }
                    let checked =
                        unsafe { doc.api.FPDFAnnot_IsChecked(form.handle, annot.handle) } != 0;
                    if checked && !export.is_empty() {
                        existing.field.value = FormValue::Radio(Some(export));
                    } else if existing.field.value == FormValue::Radio(None) {
                        if let Some(state) = radio_state_fallback(doc, form, &annot) {
                            existing.field.value = FormValue::Radio(Some(state));
                        }
                    }
                }
                continue;
            }

            let mut options = Vec::new();
            let value = match kind {
                FormFieldKind::Text => {
                    let text = read_utf16_field(|buf, len| unsafe {
                        doc.api
                            .FPDFAnnot_GetFormFieldValue(form.handle, annot.handle, buf, len)
                    });
                    FormValue::Text(text)
                }
                FormFieldKind::Checkbox => {
                    let checked =
                        unsafe { doc.api.FPDFAnnot_IsChecked(form.handle, annot.handle) } != 0;
                    FormValue::Checkbox(checked)
                }
                FormFieldKind::Radio => {
                    let export = read_utf16_field(|buf, len| unsafe {
                        doc.api.FPDFAnnot_GetFormFieldExportValue(
                            form.handle,
                            annot.handle,
                            buf,
                            len,
                        )
                    });
                    if !export.is_empty() {
                        options.push(export.clone());
                    }
                    let checked =
                        unsafe { doc.api.FPDFAnnot_IsChecked(form.handle, annot.handle) } != 0;
                    let selected = if checked && !export.is_empty() {
                        Some(export)
                    } else {
                        radio_state_fallback(doc, form, &annot)
                    };
                    FormValue::Radio(selected)
                }
                FormFieldKind::Combo => {
                    let opt_count =
                        unsafe { doc.api.FPDFAnnot_GetOptionCount(form.handle, annot.handle) };
                    let mut selected = None;
                    for i in 0..opt_count.max(0) {
                        let label = read_utf16_field(|buf, len| unsafe {
                            doc.api
                                .FPDFAnnot_GetOptionLabel(form.handle, annot.handle, i, buf, len)
                        });
                        if unsafe {
                            doc.api
                                .FPDFAnnot_IsOptionSelected(form.handle, annot.handle, i)
                        } != 0
                            && selected.is_none()
                        {
                            selected = Some(label.clone());
                        }
                        options.push(label);
                    }
                    if selected.is_none() {
                        let raw_val = read_utf16_field(|buf, len| unsafe {
                            doc.api
                                .FPDFAnnot_GetFormFieldValue(form.handle, annot.handle, buf, len)
                        });
                        if !raw_val.is_empty() {
                            selected = Some(raw_val);
                        }
                    }
                    FormValue::Combo(selected)
                }
                FormFieldKind::List => {
                    let opt_count =
                        unsafe { doc.api.FPDFAnnot_GetOptionCount(form.handle, annot.handle) };
                    let mut selected = Vec::new();
                    for i in 0..opt_count.max(0) {
                        let label = read_utf16_field(|buf, len| unsafe {
                            doc.api
                                .FPDFAnnot_GetOptionLabel(form.handle, annot.handle, i, buf, len)
                        });
                        if unsafe {
                            doc.api
                                .FPDFAnnot_IsOptionSelected(form.handle, annot.handle, i)
                        } != 0
                        {
                            selected.push(label.clone());
                        }
                        options.push(label);
                    }
                    if selected.is_empty() {
                        let raw_val = read_utf16_field(|buf, len| unsafe {
                            doc.api
                                .FPDFAnnot_GetFormFieldValue(form.handle, annot.handle, buf, len)
                        });
                        if !raw_val.is_empty() {
                            selected.push(raw_val);
                        }
                    }
                    FormValue::List(selected)
                }
                FormFieldKind::PushButton | FormFieldKind::Signature | FormFieldKind::Unknown => {
                    FormValue::None
                }
            };

            order.push(name.clone());
            records.insert(
                name.clone(),
                FieldRecord {
                    field: FormField {
                        name,
                        kind,
                        value,
                        options,
                        read_only: flags & FF_READ_ONLY != 0,
                        multiline: kind == FormFieldKind::Text && (flags & FF_MULTILINE != 0),
                        multi_select: kind == FormFieldKind::List && (flags & FF_MULTISELECT != 0),
                        editable_combo: kind == FormFieldKind::Combo && (flags & FF_EDIT != 0),
                        pages: vec![page_u],
                    },
                    flags,
                },
            );
        }
    }

    Ok(order
        .into_iter()
        .filter_map(|name| records.remove(&name))
        .collect())
}

fn validate_fill_plan(
    fields: &[FieldRecord],
    values: &BTreeMap<String, FormValue>,
) -> Result<(), FormError> {
    let by_name: BTreeMap<&str, &FieldRecord> = fields
        .iter()
        .map(|rec| (rec.field.name.as_str(), rec))
        .collect();

    for (name, desired) in values {
        let Some(rec) = by_name.get(name.as_str()) else {
            return Err(FormError::FieldNotFound(name.clone()));
        };
        if rec.field.read_only {
            return Err(FormError::FieldReadOnly(name.clone()));
        }
        match (rec.field.kind, desired) {
            (FormFieldKind::Text, FormValue::Text(_)) => {}
            (FormFieldKind::Checkbox, FormValue::Checkbox(_)) => {}
            (FormFieldKind::Radio, FormValue::Radio(Some(opt))) => {
                if !rec.field.options.contains(opt) {
                    return Err(FormError::InvalidValue {
                        field: name.clone(),
                        reason: format!(
                            "unknown radio option {opt:?}; valid options: {:?}",
                            rec.field.options
                        ),
                    });
                }
            }
            (FormFieldKind::Radio, FormValue::Radio(None)) => {
                if rec.flags & FF_NO_TOGGLE_TO_OFF != 0 {
                    return Err(FormError::InvalidValue {
                        field: name.clone(),
                        reason: "radio group forbids deselecting all options".into(),
                    });
                }
            }
            (FormFieldKind::Combo, FormValue::Combo(Some(opt))) => {
                let editable = rec.flags & FF_EDIT != 0;
                if !editable && !rec.field.options.contains(opt) {
                    return Err(FormError::InvalidValue {
                        field: name.clone(),
                        reason: format!(
                            "unknown combo option {opt:?}; valid options: {:?}",
                            rec.field.options
                        ),
                    });
                }
            }
            (FormFieldKind::Combo, FormValue::Combo(None)) => {
                if rec.flags & FF_EDIT == 0 {
                    return Err(FormError::InvalidValue {
                        field: name.clone(),
                        reason: "non-editable combo box cannot be cleared".into(),
                    });
                }
            }
            (FormFieldKind::List, FormValue::List(selected)) => {
                if selected.len() > 1 && !rec.field.multi_select {
                    return Err(FormError::InvalidValue {
                        field: name.clone(),
                        reason: "list box does not allow multiple selections".into(),
                    });
                }
                for opt in selected {
                    if !rec.field.options.contains(opt) {
                        return Err(FormError::InvalidValue {
                            field: name.clone(),
                            reason: format!(
                                "unknown list option {opt:?}; valid options: {:?}",
                                rec.field.options
                            ),
                        });
                    }
                }
            }
            (kind, value) => {
                return Err(FormError::InvalidValue {
                    field: name.clone(),
                    reason: format!("value {value:?} does not match field kind {kind:?}"),
                });
            }
        }
    }
    Ok(())
}

fn click_widget_center(form: &FormEnv<'_>, page: &FormPage<'_>, annot: &Annot<'_>) -> bool {
    let mut rect = FS_RECTF {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    if unsafe { page.api.FPDFAnnot_GetRect(annot.handle, &mut rect) } == 0 {
        return false;
    }
    let cx = f64::from((rect.left + rect.right) * 0.5);
    let cy = f64::from((rect.bottom + rect.top) * 0.5);
    unsafe {
        page.api
            .FORM_OnLButtonDown(form.handle, page.handle, 0, cx, cy);
        page.api
            .FORM_OnLButtonUp(form.handle, page.handle, 0, cx, cy);
    }
    true
}

fn toggle_button_widget(
    form: &FormEnv<'_>,
    page: &FormPage<'_>,
    annot: &Annot<'_>,
    want_checked: bool,
) -> bool {
    click_widget_center(form, page, annot);
    unsafe { page.api.FORM_ForceToKillFocus(form.handle) };
    if (unsafe { page.api.FPDFAnnot_IsChecked(form.handle, annot.handle) } != 0) == want_checked {
        return true;
    }
    // Fallback: focus the widget directly and press Space.
    if unsafe { page.api.FORM_SetFocusedAnnot(form.handle, annot.handle) } != 0 {
        unsafe {
            page.api
                .FORM_OnKeyDown(form.handle, page.handle, FWL_VKEY_SPACE, 0);
            page.api
                .FORM_OnKeyUp(form.handle, page.handle, FWL_VKEY_SPACE, 0);
            page.api.FORM_ForceToKillFocus(form.handle);
        }
    }
    (unsafe { page.api.FPDFAnnot_IsChecked(form.handle, annot.handle) } != 0) == want_checked
}

fn apply_values(
    doc: &RawDoc<'_>,
    form: &FormEnv<'_>,
    values: &BTreeMap<String, FormValue>,
) -> Result<(), FormError> {
    if values.is_empty() {
        return Ok(());
    }
    let page_count = unsafe { doc.api.FPDF_GetPageCount(doc.handle) };
    for page_index in 0..page_count {
        let Some(page) = FormPage::open(doc, page_index, Some(form)) else {
            return Err(FormError::Unreadable);
        };
        let annot_count = unsafe { doc.api.FPDFPage_GetAnnotCount(page.handle) };
        for annot_index in 0..annot_count {
            let Some(annot) = Annot::get(&page, annot_index) else {
                continue;
            };
            if unsafe { doc.api.FPDFAnnot_GetSubtype(annot.handle) } != FPDF_ANNOT_WIDGET {
                continue;
            }
            let name = read_utf16_field(|buf, len| unsafe {
                doc.api
                    .FPDFAnnot_GetFormFieldName(form.handle, annot.handle, buf, len)
            });
            let Some(desired) = values.get(&name) else {
                continue;
            };
            let raw_type = unsafe {
                doc.api
                    .FPDFAnnot_GetFormFieldType(form.handle, annot.handle)
            };
            let kind = field_kind_from_raw(raw_type);

            match (kind, desired) {
                (FormFieldKind::Text, FormValue::Text(text)) => {
                    let focused =
                        unsafe { doc.api.FORM_SetFocusedAnnot(form.handle, annot.handle) } != 0;
                    if !focused {
                        return Err(FormError::InvalidValue {
                            field: name,
                            reason: "PDFium could not focus text field".into(),
                        });
                    }
                    unsafe {
                        doc.api.FORM_SelectAllText(form.handle, page.handle);
                    }
                    let wide = to_utf16_nul(text);
                    unsafe {
                        doc.api
                            .FORM_ReplaceSelection(form.handle, page.handle, wide.as_ptr());
                        doc.api.FORM_ForceToKillFocus(form.handle);
                    }
                }
                (FormFieldKind::Checkbox, FormValue::Checkbox(want)) => {
                    let is_checked =
                        unsafe { doc.api.FPDFAnnot_IsChecked(form.handle, annot.handle) } != 0;
                    if is_checked != *want && !toggle_button_widget(form, &page, &annot, *want) {
                        return Err(FormError::InvalidValue {
                            field: name,
                            reason: format!("PDFium could not set checkbox to {want}"),
                        });
                    }
                }
                (FormFieldKind::Radio, FormValue::Radio(want)) => {
                    let export = read_utf16_field(|buf, len| unsafe {
                        doc.api.FPDFAnnot_GetFormFieldExportValue(
                            form.handle,
                            annot.handle,
                            buf,
                            len,
                        )
                    });
                    let is_checked =
                        unsafe { doc.api.FPDFAnnot_IsChecked(form.handle, annot.handle) } != 0;
                    match want {
                        Some(target) if target == &export => {
                            if !is_checked && !toggle_button_widget(form, &page, &annot, true) {
                                return Err(FormError::InvalidValue {
                                    field: name,
                                    reason: format!(
                                        "PDFium could not select radio option {target:?}"
                                    ),
                                });
                            }
                        }
                        None if is_checked && !toggle_button_widget(form, &page, &annot, false) => {
                            return Err(FormError::InvalidValue {
                                field: name,
                                reason: "PDFium could not deselect radio option".into(),
                            });
                        }
                        _ => {}
                    }
                }
                (FormFieldKind::Combo, FormValue::Combo(want)) => {
                    let opt_count =
                        unsafe { doc.api.FPDFAnnot_GetOptionCount(form.handle, annot.handle) };
                    let focused =
                        unsafe { doc.api.FORM_SetFocusedAnnot(form.handle, annot.handle) } != 0;
                    if !focused {
                        return Err(FormError::InvalidValue {
                            field: name,
                            reason: "PDFium could not focus combo box".into(),
                        });
                    }
                    match want {
                        Some(target) => {
                            let mut matched = None;
                            for i in 0..opt_count.max(0) {
                                let label = read_utf16_field(|buf, len| unsafe {
                                    doc.api.FPDFAnnot_GetOptionLabel(
                                        form.handle,
                                        annot.handle,
                                        i,
                                        buf,
                                        len,
                                    )
                                });
                                if &label == target {
                                    matched = Some(i);
                                    break;
                                }
                            }
                            if let Some(idx) = matched {
                                let ok = unsafe {
                                    doc.api
                                        .FORM_SetIndexSelected(form.handle, page.handle, idx, 1)
                                } != 0;
                                if !ok {
                                    return Err(FormError::InvalidValue {
                                        field: name,
                                        reason: format!("FORM_SetIndexSelected({idx}) failed"),
                                    });
                                }
                            } else {
                                // Editable combo box custom text.
                                unsafe { doc.api.FORM_SelectAllText(form.handle, page.handle) };
                                let wide = to_utf16_nul(target);
                                unsafe {
                                    doc.api.FORM_ReplaceSelection(
                                        form.handle,
                                        page.handle,
                                        wide.as_ptr(),
                                    );
                                }
                            }
                        }
                        None => {
                            unsafe { doc.api.FORM_SelectAllText(form.handle, page.handle) };
                            let wide = to_utf16_nul("");
                            unsafe {
                                doc.api.FORM_ReplaceSelection(
                                    form.handle,
                                    page.handle,
                                    wide.as_ptr(),
                                );
                            }
                        }
                    }
                    unsafe { doc.api.FORM_ForceToKillFocus(form.handle) };
                }
                (FormFieldKind::List, FormValue::List(targets)) => {
                    let opt_count =
                        unsafe { doc.api.FPDFAnnot_GetOptionCount(form.handle, annot.handle) };
                    let focused =
                        unsafe { doc.api.FORM_SetFocusedAnnot(form.handle, annot.handle) } != 0;
                    if !focused {
                        return Err(FormError::InvalidValue {
                            field: name,
                            reason: "PDFium could not focus list box".into(),
                        });
                    }
                    let mut target_indices = Vec::new();
                    for i in 0..opt_count.max(0) {
                        let label = read_utf16_field(|buf, len| unsafe {
                            doc.api
                                .FPDFAnnot_GetOptionLabel(form.handle, annot.handle, i, buf, len)
                        });
                        if targets.contains(&label) {
                            target_indices.push(i);
                        }
                    }
                    // Deselect options not in `target_indices` first.
                    for i in 0..opt_count.max(0) {
                        if !target_indices.contains(&i) {
                            let selected = unsafe {
                                doc.api.FORM_IsIndexSelected(form.handle, page.handle, i)
                            } != 0;
                            if selected {
                                unsafe {
                                    doc.api
                                        .FORM_SetIndexSelected(form.handle, page.handle, i, 0);
                                }
                            }
                        }
                    }
                    // Select requested indices via raw FORM_SetIndexSelected.
                    for idx in target_indices {
                        let ok = unsafe {
                            doc.api
                                .FORM_SetIndexSelected(form.handle, page.handle, idx, 1)
                        } != 0;
                        if !ok {
                            return Err(FormError::InvalidValue {
                                field: name,
                                reason: format!("FORM_SetIndexSelected({idx}) failed"),
                            });
                        }
                    }
                    unsafe { doc.api.FORM_ForceToKillFocus(form.handle) };
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn flatten_all_pages(doc: &RawDoc<'_>) -> Result<(), FormError> {
    let page_count = unsafe { doc.api.FPDF_GetPageCount(doc.handle) };
    for page_index in 0..page_count {
        let Some(page) = FormPage::open(doc, page_index, None) else {
            return Err(FormError::Unreadable);
        };
        let rc = unsafe { doc.api.FPDFPage_Flatten(page.handle, FLAT_PRINT) };
        if rc == FLATTEN_FAIL {
            return Err(FormError::FlattenFailed(format!(
                "FPDFPage_Flatten failed on page {}",
                page_index + 1
            )));
        }
    }
    Ok(())
}

fn verify_applied_values(
    after: &[FieldRecord],
    expected_values: &BTreeMap<String, FormValue>,
) -> Result<(), FormError> {
    let by_name: BTreeMap<&str, &FormValue> = after
        .iter()
        .map(|rec| (rec.field.name.as_str(), &rec.field.value))
        .collect();
    for (name, expected) in expected_values {
        match by_name.get(name.as_str()) {
            Some(actual) if values_match(actual, expected) => {}
            Some(actual) => {
                return Err(FormError::ValueMismatch {
                    field: name.clone(),
                    expected: expected.clone(),
                    actual: (*actual).clone(),
                });
            }
            None => return Err(FormError::FieldNotFound(name.clone())),
        }
    }
    Ok(())
}

/// Remove stale `/AcroForm` metadata (`/Fields`, `/NeedAppearances`, and the
/// catalog `/AcroForm` entry) after a full flatten so independent readers no
/// longer report removed widgets as form fields.
///
/// If the flattened PDF is encrypted, re-encrypts with the original
/// `EncryptionState` so encryption is never silently dropped.
fn strip_flattened_acroform(
    bytes: &[u8],
    password: Option<&SecretString>,
) -> Result<Vec<u8>, FormError> {
    let mut doc = match password {
        Some(pw) => lopdf::Document::load_mem_with_options(
            bytes,
            lopdf::LoadOptions::with_password(pw.expose_secret()),
        )
        .or_else(|_| lopdf::Document::load_mem(bytes)),
        None => lopdf::Document::load_mem(bytes),
    }
    .map_err(|err| {
        FormError::FlattenFailed(format!("lopdf could not load flattened PDF: {err}"))
    })?;

    let was_encrypted = doc.was_encrypted();
    let encryption_state = if was_encrypted {
        Some(doc.encryption_state.clone().ok_or_else(|| {
            FormError::FlattenFailed(
                "cannot preserve encryption metadata while cleaning flattened AcroForm".into(),
            )
        })?)
    } else {
        None
    };

    let acroform_ref = doc
        .catalog()
        .ok()
        .and_then(|cat| cat.get(b"AcroForm").ok().cloned());
    if acroform_ref.is_none() {
        return Ok(bytes.to_vec());
    }
    if let Some(lopdf::Object::Reference(id)) = acroform_ref {
        if let Ok(dict) = doc.get_dictionary_mut(id) {
            dict.remove(b"Fields");
            dict.remove(b"NeedAppearances");
        }
    }
    if let Ok(catalog) = doc.catalog_mut() {
        catalog.remove(b"AcroForm");
    }

    if let Some(state) = encryption_state {
        doc.encrypt(&state).map_err(|err| {
            FormError::FlattenFailed(format!("lopdf could not re-encrypt flattened PDF: {err}"))
        })?;
    }

    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|err| {
        FormError::FlattenFailed(format!("lopdf could not save cleaned flattened PDF: {err}"))
    })?;
    Ok(out)
}

/// List all AcroForm fields in `bytes`, including name, kind, current value,
/// options, read-only flag and page indices.
///
/// Choice fields (`Combo` and `List`) report display labels in
/// [`FormField::options`] and [`FormField::value`]; see [`FormValue`].
///
/// Returns [`FormError::Unsupported`]`(`[`UnsupportedFormFeature::Xfa`]`)` on
/// XFA forms and [`FormError::Unsupported`]`(`[`UnsupportedFormFeature::SecurityHandler`]`)`
/// on unsupported security handlers.
pub fn list_form_fields(
    bytes: &[u8],
    password: Option<&SecretString>,
) -> Result<Vec<FormField>, FormError> {
    with_engine(|engine| {
        let doc = RawDoc::open(engine, bytes, password)?;
        reject_if_xfa(&doc)?;
        let form = FormEnv::new(doc.handle, doc.api)?;
        let records = collect_fields(&doc, &form)?;
        Ok(records.into_iter().map(|r| r.field).collect())
    })
    .map_err(|_| FormError::Engine)?
}

fn fill_form_with_page_count(
    bytes: &[u8],
    password: Option<&SecretString>,
    values: &BTreeMap<String, FormValue>,
    options: FormFillOptions,
) -> Result<(Vec<u8>, usize), FormError> {
    if values.is_empty() && !options.flatten {
        return Err(FormError::EmptyFillRequest);
    }
    let (saved, page_count) = with_engine(|engine| {
        let doc = RawDoc::open(engine, bytes, password)?;
        reject_if_xfa(&doc)?;
        let page_count = unsafe { doc.api.FPDF_GetPageCount(doc.handle) };
        if page_count <= 0 {
            return Err(FormError::Unreadable);
        }
        check_permissions(
            &doc,
            doc.has_nonempty_password,
            !values.is_empty(),
            options.flatten,
        )?;
        let signature_status = signature_status(bytes, password)?;
        let signed = signature_status != SignatureStatus::Unsigned;
        if signature_status == SignatureStatus::ReadOnlyCertification
            || (signed && options.flatten && !options.allow_invalidate_signatures)
        {
            return Err(FormError::SignedDocument);
        }
        {
            let form = FormEnv::new(doc.handle, doc.api)?;
            let fields = collect_fields(&doc, &form)?;
            validate_fill_plan(&fields, values)?;
            apply_values(&doc, &form, values)?;
            if !values.is_empty() {
                let after = collect_fields(&doc, &form)?;
                verify_applied_values(&after, values)?;
            }
        }
        if options.flatten {
            flatten_all_pages(&doc)?;
        }
        let save_flags = if signed && !options.flatten {
            FPDF_INCREMENTAL
        } else {
            0
        };
        let saved = save_document(&doc, save_flags)?;
        Ok((saved, page_count as usize))
    })
    .map_err(|_| FormError::Engine)??;

    let saved = if options.flatten {
        strip_flattened_acroform(&saved, password)?
    } else {
        saved
    };
    Ok((saved, page_count))
}

/// Fill AcroForm fields in `bytes` and optionally flatten all pages, returning
/// the new PDF bytes in memory. Writes nothing to disk.
///
/// - Rejects empty `values` when `options.flatten` is `false` with
///   [`FormError::EmptyFillRequest`].
/// - Reads back every modified field in memory before flattening or saving,
///   returning [`FormError::ValueMismatch`] if PDFium truncated or altered a
///   value (for example, due to `/MaxLen` or comb fields).
/// - Read-only DocMDP certification refuses changes with [`FormError::SignedDocument`].
/// - On other signed PDFs, filling without flattening saves incrementally to preserve
///   the signed byte range; flattening returns [`FormError::SignedDocument`]
///   unless [`FormFillOptions::allow_invalidate_signatures`] is `true`.
pub fn fill_form(
    bytes: &[u8],
    password: Option<&SecretString>,
    values: &BTreeMap<String, FormValue>,
    options: FormFillOptions,
) -> Result<Vec<u8>, FormError> {
    fill_form_with_page_count(bytes, password, values, options).map(|(saved, _)| saved)
}

/// Flatten all AcroForm widgets in `bytes` into static page content, returning
/// the new PDF bytes in memory. Writes nothing to disk.
pub fn flatten_form(bytes: &[u8], password: Option<&SecretString>) -> Result<Vec<u8>, FormError> {
    fill_form(
        bytes,
        password,
        &BTreeMap::new(),
        FormFillOptions {
            flatten: true,
            ..Default::default()
        },
    )
}

/// Fill (and optionally flatten) a PDF file and publish the verified result as
/// a create-only new file next to `source_path` via the S2 safe output writer.
///
/// Any invalid input, unsupported XFA form, permission error, signed-document
/// refusal, empty fill request, or field error returns an error before
/// creating any file on disk.
pub fn fill_form_to_file(
    source_path: &Path,
    password: Option<&SecretString>,
    values: &BTreeMap<String, FormValue>,
    options: FormFillOptions,
    output_name: Option<&str>,
) -> Result<PublishedOutput, FormWriteError> {
    fill_form_to_file_inner(source_path, password, values, options, output_name, None)
}

/// Fill a PDF and verify its new copy with cancellation before publication.
pub fn fill_form_to_file_with_cancel(
    source_path: &Path,
    password: Option<&SecretString>,
    values: &BTreeMap<String, FormValue>,
    options: FormFillOptions,
    cancel: &AtomicBool,
) -> Result<PublishedOutput, FormWriteError> {
    fill_form_to_file_inner(source_path, password, values, options, None, Some(cancel))
}

fn fill_form_to_file_inner(
    source_path: &Path,
    password: Option<&SecretString>,
    values: &BTreeMap<String, FormValue>,
    options: FormFillOptions,
    output_name: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<PublishedOutput, FormWriteError> {
    check_cancel(cancel)?;
    if values.is_empty() && !options.flatten {
        return Err(FormError::EmptyFillRequest.into());
    }
    let source_bytes = std::fs::read(source_path)
        .map_err(|err| FormWriteError::Output(OutputError::Io(err.into())))?;
    check_cancel(cancel)?;
    let (filled_bytes, expected_pages) =
        fill_form_with_page_count(&source_bytes, password, values, options)?;

    let target = match output_name {
        Some(name) => OutputTarget::NextTo(name.to_string()),
        None => {
            let tag = if options.flatten {
                "flattened"
            } else {
                "filled"
            };
            OutputTarget::tagged_next_to(source_path, tag)?
        }
    };

    let expected_values = values.clone();
    let flattened = options.flatten;
    let mut check = OutputCheck::new()
        .expected_pages(expected_pages)
        .with_post_condition(move |verified| {
            let listed = list_form_fields(verified.bytes, password)
                .map_err(|err| format!("form readback failed: {err}"))?;
            if flattened {
                if !listed.is_empty() {
                    return Err(format!(
                        "expected 0 form fields after flatten, found {}",
                        listed.len()
                    ));
                }
            } else {
                let by_name: BTreeMap<String, FormValue> =
                    listed.into_iter().map(|f| (f.name, f.value)).collect();
                for (name, expected) in &expected_values {
                    match by_name.get(name) {
                        Some(actual) if values_match(actual, expected) => {}
                        Some(actual) => {
                            return Err(format!(
                                "field {name:?} read back as {actual:?}, expected {expected:?}"
                            ));
                        }
                        None => {
                            return Err(format!("field {name:?} missing after fill"));
                        }
                    }
                }
            }
            Ok(())
        });
    if let Some(pw) = password {
        check = check.with_password(pw);
    }
    check.cancel = cancel;

    let published = write_output(source_path, &target, None, &filled_bytes, check)?;
    Ok(published)
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn values_match(actual: &FormValue, expected: &FormValue) -> bool {
    match (actual, expected) {
        (FormValue::Text(a), FormValue::Text(b)) => normalize_newlines(a) == normalize_newlines(b),
        (FormValue::List(a), FormValue::List(b)) => {
            let a_set: BTreeSet<&str> = a.iter().map(String::as_str).collect();
            let b_set: BTreeSet<&str> = b.iter().map(String::as_str).collect();
            a_set == b_set
        }
        _ => actual == expected,
    }
}

/// Flatten a PDF file and publish the verified result as a create-only new file
/// next to `source_path` via the S2 safe output writer.
pub fn flatten_form_to_file(
    source_path: &Path,
    password: Option<&SecretString>,
    output_name: Option<&str>,
) -> Result<PublishedOutput, FormWriteError> {
    fill_form_to_file(
        source_path,
        password,
        &BTreeMap::new(),
        FormFillOptions {
            flatten: true,
            ..Default::default()
        },
        output_name,
    )
}
