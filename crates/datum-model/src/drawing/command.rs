//! Common `drawing` command shared by the window, CLI and MCP: opens an existing standalone
//! drawing, applies sheet edits in order and optionally saves and exports PDF.

use std::path::Path;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::document::{DrawingDocument, DrawingSession, absolute_path};
use super::{PdfOverrides, write_pdf_files};

/// Parameters of the `drawing` command (D398, D452–D474).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrawingCommand {
    /// Existing standalone drawing file (`.drawing.json`).
    pub path: std::path::PathBuf,
    /// Sequential sheet edits; an error leaves the file untouched.
    #[serde(default)]
    pub edits: Vec<DrawingEdit>,
    /// Write the edited drawing back to `path`; without it nothing is saved.
    #[serde(default)]
    pub save: bool,
    /// Optional PDF output path; rejected for unsaved edits.
    #[serde(default)]
    pub pdf: Option<std::path::PathBuf>,
    /// Override the monochrome switch for this PDF only.
    #[serde(default)]
    pub monochrome: Option<bool>,
    /// Override the thin lines switch for this PDF only.
    #[serde(default)]
    pub thin_lines: Option<bool>,
}

/// One sheet edit of the `drawing` command, applied in the given order.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum DrawingEdit {
    RenameSheet {
        index: usize,
        name: String,
    },
    AddSheet {
        standard: String,
        format: String,
    },
    RemoveSheet {
        index: usize,
    },
    UpdateSheetFormat {
        index: usize,
        format: String,
        #[serde(default)]
        orientation: Option<String>,
    },
    UpdateSheetStandard {
        index: usize,
        standard: String,
    },
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(a, b)| a == b)
}

fn check_pdf_target(pdf: &Path, doc: &DrawingDocument) -> Result<(), String> {
    if pdf.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json")) {
        return Err(format!("PDF output `{}` must not be a JSON file", pdf.display()));
    }
    let target = absolute_path(pdf)?;
    let mut inputs = vec![doc.path().to_path_buf()];
    inputs.extend(doc.source_paths()?);
    for input in inputs {
        let source = absolute_path(&input)?;
        if target == source || same_file(pdf, &input) {
            return Err(format!("PDF output `{}` would overwrite drawing input `{}`", pdf.display(), input.display()));
        }
    }
    Ok(())
}

/// Runs the shared `drawing` command and returns `sheets`, `saved` and `pages`.
pub fn run_drawing(command: &DrawingCommand) -> Result<Value, String> {
    let mut session = DrawingSession::open(&command.path)?;
    if let Some(pdf) = &command.pdf {
        check_pdf_target(pdf, session.doc())?;
    }
    for edit in &command.edits {
        match edit {
            DrawingEdit::RenameSheet { index, name } => session.rename_sheet(*index, name)?,
            DrawingEdit::AddSheet { standard, format } => {
                session.add_sheet(standard, format)?;
            }
            DrawingEdit::RemoveSheet { index } => session.remove_sheet(*index)?,
            DrawingEdit::UpdateSheetFormat { index, format, orientation } => {
                session.update_sheet_format(*index, format, orientation.as_deref())?;
            }
            DrawingEdit::UpdateSheetStandard { index, standard } => session.update_sheet_standard(*index, standard)?,
        }
    }
    if command.pdf.is_some() && session.is_modified() && !command.save {
        return Err("drawing edits require `save: true` before exporting PDF".into());
    }
    let saved = command.save;
    if saved {
        session.save()?;
    }
    let pages = match &command.pdf {
        Some(pdf) => {
            let options = PdfOverrides { monochrome: command.monochrome, thin_lines: command.thin_lines };
            let project = crate::workspace::project_root(&command.path);
            write_pdf_files([command.path.as_path()], None, project.as_deref(), pdf, options)
                .map_err(|error| if saved { format!("PDF export failed after the drawing was saved: {error}") } else { error })?
        }
        None => 0,
    };
    Ok(json!({"sheets": session.doc().sheets(), "saved": saved, "pages": pages}))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn project_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("datum-drawing-command-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("models")).unwrap();
        fs::create_dir_all(dir.join("drawings")).unwrap();
        fs::write(dir.join("datum-project.json"), "{}").unwrap();
        let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/flange.json");
        fs::copy(model, dir.join("models/flange.json")).unwrap();
        dir
    }

    fn drawing_text() -> String {
        include_str!("../../../../tests/drawings/flange.drawing.json").to_owned()
    }

    #[test]
    fn two_drawings_from_one_model_edit_save_pdf_and_keep_source_unchanged() {
        let dir = project_dir("two");
        let model = dir.join("models/flange.json");
        let first = dir.join("drawings/first.drawing.json");
        let second = dir.join("drawings/second.drawing.json");
        let copy = dir.join("drawings/copy.drawing.json");
        let text = drawing_text();
        for path in [&first, &second, &copy] {
            fs::write(path, &text).unwrap();
        }
        let source_bytes = fs::read(&model).unwrap();
        let second_bytes = fs::read(&second).unwrap();
        let pdf = dir.join("first.pdf");
        let result = run_drawing(&DrawingCommand {
            path: first.clone(),
            edits: vec![
                DrawingEdit::RenameSheet { index: 0, name: "main".into() },
                DrawingEdit::AddSheet { standard: "ESKD".into(), format: "A3".into() },
                DrawingEdit::UpdateSheetFormat { index: 0, format: "A3".into(), orientation: Some("landscape".into()) },
                DrawingEdit::UpdateSheetStandard { index: 0, standard: "ESKD".into() },
            ],
            save: true,
            pdf: Some(pdf.clone()),
            monochrome: Some(true),
            thin_lines: Some(false),
        })
        .unwrap();
        assert_eq!(result["saved"], json!(true));
        assert_eq!(result["pages"], json!(2));
        let sheets = result["sheets"].as_array().unwrap();
        assert_eq!(sheets.len(), 2);
        assert_eq!(sheets[0]["name"], json!("main"));
        assert_eq!(sheets[0]["format"], json!("A3"));
        assert_eq!(sheets[0]["orientation"], json!("landscape"));
        assert_eq!(sheets[1]["name"], json!("sheet"));
        assert_eq!(sheets[1]["format"], json!("A3"));
        let saved: Value = serde_json::from_slice(&fs::read(&first).unwrap()).unwrap();
        assert_eq!(saved["sheets"].as_array().unwrap().len(), 2);
        let bytes = fs::read(&pdf).unwrap();
        assert!(bytes.starts_with(b"%PDF-"), "PDF signature expected");
        assert_eq!(fs::read(&model).unwrap(), source_bytes, "source model changed");
        assert_eq!(fs::read(&second).unwrap(), second_bytes, "second drawing changed");
        assert_eq!(fs::read(&copy).unwrap(), text.as_bytes(), "copied drawing changed");

        // Add and remove a sheet on the copy, save, then delete the copy: source and second stay unchanged.
        let copy_result = run_drawing(&DrawingCommand {
            path: copy.clone(),
            edits: vec![DrawingEdit::AddSheet { standard: "ESKD".into(), format: "A4".into() }, DrawingEdit::RemoveSheet { index: 1 }],
            save: true,
            pdf: None,
            monochrome: None,
            thin_lines: None,
        })
        .unwrap();
        assert_eq!(copy_result["saved"], json!(true));
        assert_eq!(copy_result["pages"], json!(0));
        assert_eq!(copy_result["sheets"].as_array().unwrap().len(), 1);
        fs::remove_file(&copy).unwrap();
        assert!(!copy.exists());
        assert_eq!(fs::read(&model).unwrap(), source_bytes);
        assert_eq!(fs::read(&second).unwrap(), second_bytes);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bad_edits_unsaved_pdf_and_json_overwrite_leave_disk_untouched() {
        let dir = project_dir("errors");
        let model = dir.join("models/flange.json");
        let first = dir.join("drawings/first.drawing.json");
        let text = drawing_text();
        fs::write(&first, &text).unwrap();
        let original = fs::read(&first).unwrap();
        let model_bytes = fs::read(&model).unwrap();

        let failed = run_drawing(&DrawingCommand {
            path: first.clone(),
            edits: vec![DrawingEdit::RenameSheet { index: 0, name: "main".into() }, DrawingEdit::RenameSheet { index: 1, name: "lost".into() }],
            save: true,
            pdf: Some(dir.join("failed.pdf")),
            monochrome: None,
            thin_lines: None,
        })
        .unwrap_err();
        assert!(failed.contains("unknown drawing sheet"), "{failed}");
        assert_eq!(fs::read(&first).unwrap(), original, "failed edit touched the drawing");
        assert!(!dir.join("failed.pdf").exists());

        let preview = run_drawing(&DrawingCommand {
            path: first.clone(),
            edits: vec![DrawingEdit::RenameSheet { index: 0, name: "main".into() }],
            save: false,
            pdf: None,
            monochrome: None,
            thin_lines: None,
        })
        .unwrap();
        assert_eq!(preview["saved"], json!(false));
        assert_eq!(preview["sheets"][0]["name"], json!("main"));
        assert_eq!(preview["pages"], json!(0));
        assert_eq!(fs::read(&first).unwrap(), original, "edits without save wrote the drawing");

        let stale = dir.join("stale.pdf");
        let error = run_drawing(&DrawingCommand {
            path: first.clone(),
            edits: vec![DrawingEdit::RenameSheet { index: 0, name: "main".into() }],
            save: false,
            pdf: Some(stale.clone()),
            monochrome: None,
            thin_lines: None,
        })
        .unwrap_err();
        assert!(error.contains("save"), "{error}");
        assert!(!stale.exists(), "PDF of unsaved edits was written");
        assert_eq!(fs::read(&first).unwrap(), original);

        let exported = run_drawing(&DrawingCommand {
            path: first.clone(),
            edits: Vec::new(),
            save: false,
            pdf: Some(stale.clone()),
            monochrome: None,
            thin_lines: Some(true),
        })
        .unwrap();
        assert_eq!(exported["pages"], json!(1));
        assert!(fs::read(&stale).unwrap().starts_with(b"%PDF-"));
        assert_eq!(fs::read(&first).unwrap(), original);

        for target in [&first, &model] {
            let before = fs::read(target).unwrap();
            let error = run_drawing(&DrawingCommand {
                path: first.clone(),
                edits: Vec::new(),
                save: true,
                pdf: Some(target.clone()),
                monochrome: None,
                thin_lines: None,
            })
            .unwrap_err();
            assert!(error.contains("PDF output"), "{error}");
            assert_eq!(fs::read(target).unwrap(), before);
        }
        let other_json = dir.join("other.json");
        fs::write(&other_json, b"keep").unwrap();
        let error = run_drawing(&DrawingCommand {
            path: first.clone(),
            edits: Vec::new(),
            save: false,
            pdf: Some(other_json.clone()),
            monochrome: None,
            thin_lines: None,
        })
        .unwrap_err();
        assert!(error.contains("JSON"), "{error}");
        assert_eq!(fs::read(&other_json).unwrap(), b"keep");
        assert_eq!(fs::read(&first).unwrap(), original);
        assert_eq!(fs::read(&model).unwrap(), model_bytes);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdf_export_replaces_links_without_touching_sources_or_foreign_temp() {
        let dir = project_dir("links");
        let model = dir.join("models/flange.json");
        let drawing = dir.join("drawings/first.drawing.json");
        fs::write(&drawing, drawing_text()).unwrap();
        let source_bytes = fs::read(&model).unwrap();

        let link = dir.join("link.pdf");
        fs::hard_link(&model, &link).unwrap();
        let result = run_drawing(&DrawingCommand {
            path: drawing.clone(),
            edits: Vec::new(),
            save: false,
            pdf: Some(link.clone()),
            monochrome: None,
            thin_lines: None,
        })
        .unwrap();
        assert_eq!(result["pages"], json!(1));
        assert!(fs::read(&link).unwrap().starts_with(b"%PDF-"), "rename must replace the link entry, not its target");
        assert_eq!(fs::read(&model).unwrap(), source_bytes, "hard-linked source was modified");

        let pdf = dir.join("blocked.pdf");
        let temp = pdf.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&temp, b"other writer").unwrap();
        assert!(
            run_drawing(&DrawingCommand {
                path: drawing.clone(),
                edits: Vec::new(),
                save: false,
                pdf: Some(pdf.clone()),
                monochrome: None,
                thin_lines: None,
            })
            .is_err()
        );
        assert!(!pdf.exists());
        assert_eq!(fs::read(&temp).unwrap(), b"other writer", "foreign temporary file was removed or overwritten");
        assert_eq!(fs::read(&model).unwrap(), source_bytes);
        fs::remove_file(&temp).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdf_failure_after_save_reports_the_saved_drawing() {
        let dir = project_dir("saved");
        let model = dir.join("models/flange.json");
        let drawing = dir.join("drawings/first.drawing.json");
        fs::write(&drawing, drawing_text()).unwrap();
        fs::remove_file(&model).unwrap();
        let pdf = dir.join("out.pdf");
        let error = run_drawing(&DrawingCommand {
            path: drawing.clone(),
            edits: vec![DrawingEdit::RenameSheet { index: 0, name: "main".into() }],
            save: true,
            pdf: Some(pdf.clone()),
            monochrome: None,
            thin_lines: None,
        })
        .unwrap_err();
        assert!(error.contains("saved"), "{error}");
        assert!(!pdf.exists());
        let saved: Value = serde_json::from_slice(&fs::read(&drawing).unwrap()).unwrap();
        assert_eq!(saved["sheets"][0]["name"], json!("main"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drawing_parameters_and_edits_reject_unknown_fields() {
        assert!(serde_json::from_value::<DrawingCommand>(json!({"path": "d.json", "extra": 1})).is_err());
        assert!(
            serde_json::from_value::<DrawingCommand>(json!({
                "path": "d.json",
                "edits": [{"op": "rename_sheet", "index": 0, "name": "main", "extra": 1}]
            }))
            .is_err()
        );
        assert!(serde_json::from_value::<DrawingCommand>(json!({"path": "d.json", "edits": [{"op": "unknown"}]})).is_err());
    }
}
