//! AcroForm inspection and create-only publication.

use super::{ToolError, ToolInput, ToolOutcome};
use okilum_pdf::{
    fill_form_to_file, flatten_form_to_file, has_signatures, list_form_fields, FormField,
    FormFillOptions, FormValue, SecretString,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct FormInspection {
    pub fields: Vec<FormField>,
    pub signed: bool,
}

pub fn inspect(path: &Path, password: Option<&SecretString>) -> Result<FormInspection, String> {
    let bytes = crate::doc_worker::read_pdf(path).map_err(|err| err.to_string())?;
    let fields = list_form_fields(&bytes, password).map_err(|err| err.to_string())?;
    let signed = !fields.is_empty()
        && has_signatures(&bytes, password)
            .map_err(|err| format!("Could not determine the PDF signature status: {err:?}"))?;
    Ok(FormInspection { fields, signed })
}

#[derive(Default)]
pub struct FormRequest {
    pub values: BTreeMap<String, FormValue>,
    pub options: FormFillOptions,
}

pub fn output_tag(flatten: bool) -> &'static str {
    if flatten {
        "flattened"
    } else {
        "filled"
    }
}

pub(super) fn run(
    input: ToolInput,
    progress: &dyn Fn(usize, usize, String),
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let source = input.source_path.ok_or(ToolError::NoDocument)?;
    let FormRequest { values, options } = input.form;
    let password = input.password.as_ref();
    let tag = output_tag(options.flatten);
    progress(0, 1, format!("Saving {tag} copy…"));
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    let result = if options.flatten && values.is_empty() && !options.allow_invalidate_signatures {
        flatten_form_to_file(&source, password, None)
    } else {
        fill_form_to_file(&source, password, &values, options, None)
    };
    let published = result.map_err(ToolError::Form)?;
    progress(1, 1, format!("Verified {tag} copy"));
    let summary = if options.flatten {
        "Flattened copy saved"
    } else {
        "Filled copy saved"
    };
    Ok(ToolOutcome::PdfWritten {
        published,
        summary: summary.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{run_tool, ToolId};
    use okilum_pdf::{fixture, FormError, FormWriteError};
    use std::{fs, path::PathBuf};

    fn run_copy(source: &Path, form: FormRequest) -> Result<PathBuf, ToolError> {
        let outcome = run_tool(
            ToolInput {
                tool: ToolId::FillForms,
                source_path: Some(source.to_path_buf()),
                all_paths: vec![],
                page_options: Default::default(),
                password: None,
                form,
                create: Default::default(),
                write_images_to_folder: false,
            },
            &|_, _, _| {},
            &AtomicBool::new(false),
        )?;
        let ToolOutcome::PdfWritten { published, .. } = outcome else {
            panic!("expected a PDF output");
        };
        Ok(published.path)
    }

    #[test]
    fn lists_and_fills_fields_in_a_new_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Form.pdf");
        let original = fixture::forms(false);
        fs::write(&source, &original).unwrap();
        let inspection = inspect(&source, None).unwrap();
        assert!(!inspection.signed);
        assert!(inspection
            .fields
            .iter()
            .any(|field| field.name == "id" && field.read_only));
        assert!(inspection
            .fields
            .iter()
            .any(|field| field.name == "notes" && field.multiline));
        let values = BTreeMap::from([("name".into(), FormValue::Text("Morgan Taylor".into()))]);
        let output = run_copy(
            &source,
            FormRequest {
                values,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(output, dir.path().join("Form (filled).pdf"));
        assert!(inspect(&output, None).unwrap().fields.iter().any(|field| {
            field.name == "name" && field.value == FormValue::Text("Morgan Taylor".into())
        }));
        assert_eq!(fs::read(&source).unwrap(), original);
    }

    #[test]
    fn empty_fill_request_creates_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Form.pdf");
        fs::write(&source, fixture::forms(false)).unwrap();
        assert!(matches!(
            run_copy(&source, FormRequest::default()),
            Err(ToolError::Form(FormWriteError::Form(
                FormError::EmptyFillRequest
            )))
        ));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn flattens_with_or_without_edits() {
        let dir = tempfile::tempdir().unwrap();
        for (name, values) in [
            ("Existing", BTreeMap::new()),
            (
                "Edited",
                BTreeMap::from([("name".into(), FormValue::Text("Morgan Taylor".into()))]),
            ),
        ] {
            let source = dir.path().join(format!("{name}.pdf"));
            let original = fixture::forms(false);
            fs::write(&source, &original).unwrap();
            let output = run_copy(
                &source,
                FormRequest {
                    values,
                    options: FormFillOptions {
                        flatten: true,
                        ..Default::default()
                    },
                },
            )
            .unwrap();
            assert_eq!(output, dir.path().join(format!("{name} (flattened).pdf")));
            assert!(inspect(&output, None).unwrap().fields.is_empty());
            assert_eq!(fs::read(&source).unwrap(), original);
        }
    }

    #[test]
    fn flatten_requires_consent_for_signatures() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Signed.pdf");
        fs::write(&source, fixture::signed()).unwrap();
        assert!(matches!(
            run_copy(
                &source,
                FormRequest {
                    options: FormFillOptions {
                        flatten: true,
                        ..Default::default()
                    },
                    ..Default::default()
                }
            ),
            Err(ToolError::Form(FormWriteError::Form(
                FormError::SignedDocument
            )))
        ));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
