//! Common `drawing` command shared by the window, CLI and MCP: opens an existing standalone
//! drawing, applies sheet edits in order and optionally saves and exports PDF.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::document::{DrawingDocument, DrawingSession, absolute_path, extract_embedded_drawing};
use super::{PdfOverrides, ProjectionDirection, ProjectionSide, dimensions::DimensionView, write_pdf_files};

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

/// Parameters of the `extract_drawing` command: move embedded drawing sheets of a legacy model
/// into a pair of files next to it (D452, В1.5 §4).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExtractDrawingCommand {
    /// Existing model file (`.mpt`/`.json`) with embedded drawing sheets.
    pub path: PathBuf,
    /// Model copy without sheets; default: `path` with `.mpt` beside it.
    #[serde(default)]
    pub model: Option<PathBuf>,
    /// Standalone drawing file; default: `path` with `.mdw` beside it.
    #[serde(default)]
    pub drawing: Option<PathBuf>,
}

/// Runs the shared `extract_drawing` command and returns the written paths and sheet count.
pub fn run_extract_drawing(command: &ExtractDrawingCommand) -> Result<Value, String> {
    let model = command.model.clone().unwrap_or_else(|| command.path.with_extension(crate::workspace::PART_EXT));
    let drawing = command.drawing.clone().unwrap_or_else(|| command.path.with_extension(crate::workspace::DRAWING_EXT));
    let extracted = extract_embedded_drawing(&command.path, &model, &drawing)?;
    Ok(json!({
        "model": extracted.model.display().to_string(),
        "drawing": extracted.drawing.display().to_string(),
        "sheets": extracted.sheets,
    }))
}

/// One sheet edit of the `drawing` command, applied in the given order.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum DrawingEdit {
    ProjectView {
        index: usize,
        parent: DimensionView,
        side: ProjectionSide,
    },
    OrientView {
        index: usize,
        view: DimensionView,
        direction: ProjectionDirection,
    },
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
    RenameSection {
        index: usize,
        view: DimensionView,
        letter: String,
    },
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(a, b)| a == b)
}

fn check_pdf_target(pdf: &Path, doc: &DrawingDocument) -> Result<(), String> {
    if crate::workspace::is_document_ext(pdf) {
        return Err(format!("PDF output `{}` must not be a JSON or MCADR document file", pdf.display()));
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
    let mut preview = super::DrawingPreview::default();
    for edit in &command.edits {
        match edit {
            DrawingEdit::ProjectView { index, parent, side } => {
                let doc = session.doc();
                let name = doc.sheets().get(*index).ok_or("unknown drawing sheet")?["name"].as_str().ok_or("missing sheet name")?;
                let result = preview.render(doc)?;
                if let Some(reason) = result.unavailable.get(&(name.to_string(), *parent)) {
                    return Err(reason.clone());
                }
                let page = result.pages.iter().find(|page| page.name == name).ok_or("missing drawing page")?;
                let child = doc.projected_view(*index, page, *parent, *side)?;
                session.add_view(*index, child, None)?;
            }
            DrawingEdit::OrientView { index, view, direction } => {
                session.orient_view(*index, *view, *direction, &mut preview, &|_| None)?;
            }
            DrawingEdit::RenameSheet { index, name } => session.rename_sheet(*index, name)?,
            DrawingEdit::AddSheet { standard, format } => {
                session.add_sheet(standard, format)?;
            }
            DrawingEdit::RemoveSheet { index } => session.remove_sheet(*index)?,
            DrawingEdit::UpdateSheetFormat { index, format, orientation } => {
                session.update_sheet_format(*index, format, orientation.as_deref())?;
            }
            DrawingEdit::UpdateSheetStandard { index, standard } => session.update_sheet_standard(*index, standard)?,
            DrawingEdit::RenameSection { index, view, letter } => {
                session.rename_section(*index, *view, letter, &mut preview, &|_| None)?;
            }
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
        let dir = std::env::temp_dir().join(format!("mcadr-drawing-command-{name}-{}", std::process::id()));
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
    fn projection_chain_turns_with_camera_and_round_trips() {
        use super::super::{
            ProjectionDirection::{Front, Inclined},
            ProjectionSide::{Below, Left},
        };
        let dir = project_dir("project-chain");
        let path = dir.join("drawings/chain.mdw");
        fs::write(
            dir.join("models/body.json"),
            json!({"format":"datum/1","features":[
                {"name":"body","op":"prism","polygon":[[0,0],[31,0],[31,7],[10,15],[0,15]],"z0":0,"z1":6}
            ]})
            .to_string(),
        )
        .unwrap();
        fs::write(
            &path,
            json!({"format":"datum-drawing/1","source":"../models/body.json","sheets":[
                {"name":"sheet","op":"drawing_sheet","inputs":["body"],"standard":"ESKD","format":"A4",
                 "metadata":{"drawing.views":[
                    {"direction":"top","id":1,"origin":[80,160],"scale":2},
                    {"direction":"front","id":2,"origin":[35,240],"scale":2}
                 ]}}
            ]})
            .to_string(),
        )
        .unwrap();
        let iso = ProjectionDirection::from_cube([1, -1, 1]);
        let free = Inclined { x_axis: [1., 2., 3.], normal: [-1., 3., 4.] };
        let rolled = Inclined { x_axis: [1., 0., -1.], normal: [1., -1., 1.] };
        let root = DimensionView::Instance(1);
        let command: DrawingCommand = serde_json::from_value(json!({"path":path,"save":true,"edits":[
            {"op":"orient_view","index":0,"view":root,"direction":iso},
            {"op":"project_view","index":0,"parent":root,"side":"left"},
            {"op":"project_view","index":0,"parent":{"instance":3},"side":"below"}
        ]}))
        .unwrap();
        let result = run_drawing(&command).unwrap();
        let entries = &result["sheets"][0]["metadata"]["drawing.views"];
        assert_eq!(entries[2]["side"], "left");
        assert_eq!(entries[3]["side"], "below");
        let mut session = DrawingSession::open(&path).unwrap();
        let mut preview = super::super::DrawingPreview::default();
        let original = preview.render(session.doc()).unwrap();
        let views = &original.pages[0].views;
        assert_eq!(views[2].direction, iso.projected(Left).unwrap());
        assert_eq!(views[3].direction, views[2].direction.projected(Below).unwrap());
        assert_eq!(views[2].origin[1], views[0].origin[1]);
        assert_eq!(views[3].origin[0], views[2].origin[0]);
        for direction in [rolled, free] {
            session.orient_view(0, root, direction, &mut preview, &|_| None).unwrap();
            let changed = preview.render(session.doc()).unwrap();
            let turned = &changed.pages[0].views;
            assert_eq!(turned[1], views[1]);
            assert_eq!(turned[0].direction, direction);
            assert_ne!(changed.pages[0].targets[&root].size, original.pages[0].targets[&root].size);
            assert_eq!(turned[3].direction, direction.projected(Left).unwrap().projected(Below).unwrap());
            assert_eq!(changed.computed_projections, 0);
            session.undo().unwrap();
            assert_eq!(&preview.render(session.doc()).unwrap().pages[0].views, views);
            session.redo().unwrap();
            assert_eq!(&preview.render(session.doc()).unwrap().pages[0].views, turned);
            session.undo().unwrap();
        }
        let before = fs::read(&path).unwrap();
        assert!(session.orient_view(0, DimensionView::Instance(3), Front, &mut preview, &|_| None).is_err());
        assert!(!session.is_modified());
        session.save().unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
        let pdf = dir.join("chain.pdf");
        let export = DrawingCommand { edits: vec![], save: false, pdf: Some(pdf.clone()), ..command };
        run_drawing(&export).unwrap();
        let bytes = fs::read(&pdf).unwrap();
        run_drawing(&export).unwrap();
        assert_eq!(fs::read(pdf).unwrap(), bytes);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn projection_chain_recovers_legacy_sides_before_turning_a_detached_family() {
        let dir = project_dir("turn-legacy");
        let path = dir.join("drawings/legacy.mdw");
        let mut file: Value = serde_json::from_str(&drawing_text()).unwrap();
        file["sheets"][0]["metadata"] = json!({"drawing.views":[
            {"direction":"top","parent":"front","origin":[100,180],"detached":true,"scale":10},
            {"direction":"front","origin":[30,90],"scale":10}
        ]});
        fs::write(&path, file.to_string()).unwrap();
        let iso = ProjectionDirection::from_cube([1, -1, 1]);
        let mut session = DrawingSession::open(&path).unwrap();
        let mut preview = super::super::DrawingPreview::default();
        session.orient_view(0, DimensionView::Front, iso, &mut preview, &|_| None).unwrap();
        session.save().unwrap();
        let doc = DrawingDocument::open(&path).unwrap();
        let result = preview.render(&doc).unwrap();
        let child = result.pages[0].views.iter().find(|v| v.key() == DimensionView::Top).unwrap();
        assert_eq!(child.side, Some(ProjectionSide::Below));
        assert_eq!(child.parent, Some(DimensionView::Front));
        assert_eq!(child.direction, iso.projected(ProjectionSide::Below).unwrap());
        assert_eq!(child.origin, [100., 180.]);
        fs::remove_dir_all(dir).unwrap();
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
    fn rename_section_edits_letter_and_rejects_invalid_or_used_letters() {
        let dir = project_dir("rename-section");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings");
        fs::copy(fixtures.join("flange-drill.json"), dir.join("drawings/flange-drill.json")).unwrap();
        let path = dir.join("drawings/section.drawing.json");
        let text = include_str!("../../../../tests/drawings/flange-section.drawing.json");
        fs::write(&path, text).unwrap();

        let command: DrawingCommand = serde_json::from_value(json!({
            "path": path,
            "edits": [{"op": "rename_section", "index": 0, "view": {"instance": 2}, "letter": "Б"}],
            "save": true
        }))
        .unwrap();
        let result = run_drawing(&command).unwrap();
        assert_eq!(result["saved"], json!(true));
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let sections: Vec<_> =
            saved["sheets"][0]["metadata"]["drawing.views"].as_array().unwrap().iter().filter(|view| view.get("section").is_some()).collect();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0]["section"]["letter"], json!("Б"));
        let document = DrawingDocument::open(&path).unwrap();
        let rendered = super::super::DrawingPreview::default().render(&document).unwrap();
        assert!(rendered.pages[0].sheet.texts.iter().any(|text| text.text == "Б\u{2014}Б"));
        assert!(!rendered.pages[0].sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        let section = rendered.pages[0].views.iter().find(|view| view.is_section()).unwrap();
        let mark = rendered.pages[0].section_mark_geometry(section).unwrap();
        assert_eq!(mark.texts.iter().filter(|text| text.text == "Б").count(), 2);

        // Without save the in-memory result changes but the file stays untouched.
        let before = fs::read(&path).unwrap();
        let preview = run_drawing(&DrawingCommand {
            path: path.clone(),
            edits: vec![DrawingEdit::RenameSection { index: 0, view: DimensionView::Instance(2), letter: "В".into() }],
            save: false,
            pdf: None,
            monochrome: None,
            thin_lines: None,
        })
        .unwrap();
        assert_eq!(preview["saved"], json!(false));
        let preview_section =
            preview["sheets"][0]["metadata"]["drawing.views"].as_array().unwrap().iter().find(|v| v.get("section").is_some()).unwrap();
        assert_eq!(preview_section["section"]["letter"], json!("В"));
        assert_eq!(fs::read(&path).unwrap(), before);

        // Invalid and already used letters are rejected with the file untouched.
        let error = run_drawing(&DrawingCommand {
            path: path.clone(),
            edits: vec![DrawingEdit::RenameSection { index: 0, view: DimensionView::Instance(2), letter: "Х".into() }],
            save: true,
            pdf: None,
            monochrome: None,
            thin_lines: None,
        })
        .unwrap_err();
        assert!(error.contains("invalid section letter"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);

        let two_path = dir.join("drawings/two-sections.drawing.json");
        let mut two: Value = serde_json::from_str(text).unwrap();
        let views = two["sheets"][0]["metadata"]["drawing.views"].as_array_mut().unwrap();
        views[1]["section"]["letter"] = json!("В");
        views[1]["origin"] = json!([110.0, 80.0]);
        let mut second = views[1].clone();
        second["id"] = json!(3);
        second["section"]["letter"] = json!("Б");
        second["origin"] = json!([170.0, 80.0]);
        views.push(second);
        fs::write(&two_path, serde_json::to_vec_pretty(&two).unwrap()).unwrap();
        let before_two = fs::read(&two_path).unwrap();
        let error = run_drawing(&DrawingCommand {
            path: two_path.clone(),
            edits: vec![DrawingEdit::RenameSection { index: 0, view: DimensionView::Instance(2), letter: "Б".into() }],
            save: true,
            pdf: None,
            monochrome: None,
            thin_lines: None,
        })
        .unwrap_err();
        assert!(error.contains("already used"), "{error}");
        assert_eq!(fs::read(&two_path).unwrap(), before_two);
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

    fn rich_legacy_model(project: &Path, model: &Path) {
        use crate::drawing::dimensions::DimensionView;
        use mcadr_drawing::dimension::LinearDirection;
        let mut session = crate::Session::default();
        session.execute("new", &json!({"project": project})).unwrap();
        session.execute("set_parameter", &json!({"name": "w", "value": 60})).unwrap();
        session.execute("set_parameter", &json!({"name": "h", "value": 40})).unwrap();
        session.execute("add", &json!({"name": "plate", "op": "prism", "polygon": [[0, 0], [60, 0], [60, 40], [0, 40]], "z0": 0, "z1": 10})).unwrap();
        session
            .execute(
                "add",
                &json!({
                    "name": "drawing", "op": "drawing_sheet", "inputs": ["plate"],
                    "standard": "ESKD", "format": "A4", "title_block": "form2a",
                    "properties": {"designation": "АБВГ.001.001", "title": "Крышка", "material": "Сталь"}
                }),
            )
            .unwrap();
        let page = session.drawing_pages().unwrap().0.into_iter().find(|page| page.name == "drawing").unwrap();
        let mut views = page.views.clone();
        assert!(!views.is_empty());
        views[0].origin[0] += 2.0;
        views[0].origin[1] += 2.0;
        session.execute("set_drawing_views", &json!({"sheet": "drawing", "views": serde_json::to_value(&views).unwrap()})).unwrap();
        let page = session.drawing_pages().unwrap().0.into_iter().find(|page| page.name == "drawing").unwrap();
        let targets: Vec<_> = page.dimension_views[&DimensionView::Front].targets(LinearDirection::Horizontal).collect();
        let (min_id, min_kind, min_points) = targets.iter().min_by(|a, b| a.2[0][0].total_cmp(&b.2[0][0])).unwrap();
        let (max_id, max_kind, max_points) = targets.iter().max_by(|a, b| a.2[0][0].total_cmp(&b.2[0][0])).unwrap();
        assert!(min_points != max_points && (min_id != max_id || min_kind != max_kind));
        let placement = [f64::midpoint(min_points[0][0], max_points[0][0]), min_points[0][1].min(max_points[0][1]) - 12.];
        session
            .execute(
                "add_drawing_dimension",
                &json!({"sheet": "drawing", "dimension": {
                    "view": "front", "direction": "horizontal", "placement": placement,
                    "anchors": [
                        {"id": format!("{min_id:?}"), "kind": min_kind},
                        {"id": format!("{max_id:?}"), "kind": max_kind}
                    ]
                }}),
            )
            .unwrap();
        session
            .execute("set_technical_requirements", &json!({"sheet": "drawing", "lines": ["1. *Размеры для справок.", "2. Острые кромки притупить."]}))
            .unwrap();
        session.execute("update_sheet_standard", &json!({"sheet": "drawing"})).unwrap();
        session
            .execute(
                "add",
                &json!({
                    "name": "table", "op": "drawing_sheet", "inputs": ["drawing"],
                    "standard": "ESKD", "format": "A4", "title_block": "form2a"
                }),
            )
            .unwrap();
        let template: Value = serde_json::from_str(include_str!("../../../../library/table/parameters.json")).unwrap();
        session.execute("set_sheet_table", &json!({"sheet": "table", "table": {"source": "parameters", "template": template["table"]}})).unwrap();
        session.execute("save", &json!({"path": model})).unwrap();
    }

    #[test]
    fn extract_embedded_sheets_preserves_rich_sheet_data_and_pdf() {
        let dir = std::env::temp_dir().join(format!("mcadr-extract-rich-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let project = dir.join("Старый проект");
        fs::create_dir_all(project.join("Детали")).unwrap();
        fs::write(project.join("datum-project.json"), "{}").unwrap();
        let model = project.join("Детали/Крышка.json");
        rich_legacy_model(&project, &model);
        let source_bytes = fs::read(&model).unwrap();
        let original: Value = serde_json::from_slice(&source_bytes).unwrap();
        let old_sheets: Vec<Value> = original["features"].as_array().unwrap().iter().filter(|f| f["op"] == json!("drawing_sheet")).cloned().collect();
        assert_eq!(old_sheets.len(), 2);
        use crate::drawing::dimensions::{METADATA_KEY, TECHNICAL_REQUIREMENTS_KEY};
        use crate::drawing::{STANDARD_KEY, TABLE_KEY, VIEWS_KEY};
        assert_eq!(old_sheets[0]["title_block"], json!("form2a"));
        assert_eq!(old_sheets[0]["properties"]["designation"], json!("АБВГ.001.001"));
        assert!(old_sheets[0]["metadata"][VIEWS_KEY].as_array().is_some_and(|views| views.len() == 3));
        assert!(old_sheets[0]["metadata"][METADATA_KEY].as_array().is_some_and(|dimensions| dimensions.len() == 1));
        assert!(old_sheets[0]["metadata"][STANDARD_KEY].is_object());
        assert!(old_sheets[0]["metadata"][TECHNICAL_REQUIREMENTS_KEY].as_array().is_some_and(|lines| lines.len() == 2));
        assert!(old_sheets[1]["metadata"][TABLE_KEY].is_object());
        assert_eq!(old_sheets[1]["inputs"], json!(["drawing"]));

        let old_pdf = dir.join("old.pdf");
        super::super::write_pdf_files([model.as_path()], None, Some(&project), &old_pdf, PdfOverrides::default()).unwrap();
        let old_pdf_bytes = fs::read(&old_pdf).unwrap();

        let result = run_extract_drawing(&ExtractDrawingCommand { path: model.clone(), model: None, drawing: None }).unwrap();
        let model_out = model.with_extension("mpt");
        let drawing_out = model.with_extension("mdw");
        assert_eq!(result["model"], json!(model_out.display().to_string()));
        assert_eq!(result["drawing"], json!(drawing_out.display().to_string()));
        assert_eq!(result["sheets"], json!(2));
        assert_eq!(fs::read(&model).unwrap(), source_bytes, "the source model changed");
        assert!(model_out.is_file() && drawing_out.is_file());

        let copy: Value = serde_json::from_slice(&fs::read(&model_out).unwrap()).unwrap();
        assert!(
            copy["features"].as_array().unwrap().iter().all(|feature| feature["op"] != json!("drawing_sheet")),
            "the model copy still contains drawing sheets"
        );
        let copy_doc = crate::parse_doc(&fs::read_to_string(&model_out).unwrap()).unwrap();
        assert!(copy_doc.root.nodes().iter().all(|node| !matches!(node.op, mcadr_ops::Op::DrawingSheet { .. })));
        let drawing: Value = serde_json::from_slice(&fs::read(&drawing_out).unwrap()).unwrap();
        assert_eq!(drawing["format"], json!("datum-drawing/1"));
        assert_eq!(drawing["sheets"], Value::Array(old_sheets.clone()));
        let document = DrawingDocument::open(&drawing_out).unwrap();
        assert_eq!(document.source(), Some(Path::new("Крышка.mpt")));

        let new_pdf = dir.join("new.pdf");
        super::super::write_pdf_files([drawing_out.as_path()], None, Some(&project), &new_pdf, PdfOverrides::default()).unwrap();
        assert_eq!(fs::read(&new_pdf).unwrap(), old_pdf_bytes, "PDF changed after extraction");
        let drawing_bytes = fs::read(&drawing_out).unwrap();
        DrawingSession::open(&drawing_out).unwrap().save().unwrap();
        assert_eq!(fs::read(&drawing_out).unwrap(), drawing_bytes, "reopening changed the drawing file");
        let reopened_pdf = dir.join("reopened.pdf");
        super::super::write_pdf_files([drawing_out.as_path()], None, Some(&project), &reopened_pdf, PdfOverrides::default()).unwrap();
        assert_eq!(fs::read(&reopened_pdf).unwrap(), old_pdf_bytes, "PDF changed after reopening");

        let moved = dir.join("Новый проект");
        fs::rename(&project, &moved).unwrap();
        let moved_pdf = dir.join("moved.pdf");
        super::super::write_pdf_files([moved.join("Детали/Крышка.mdw").as_path()], None, Some(&moved), &moved_pdf, PdfOverrides::default()).unwrap();
        assert_eq!(fs::read(&moved_pdf).unwrap(), old_pdf_bytes, "moving the project folder changed the drawing");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn extract_embedded_sheets_books_and_rejects_errors_without_partial_pairs() {
        let dir = std::env::temp_dir().join(format!("mcadr-extract-book-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let project = dir.join("Проект");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("mcadr-project.json"), "{}").unwrap();
        let first = project.join("Первая.json");
        rich_legacy_model(&project, &first);
        let second = project.join("Вторая.json");
        fs::write(
            &second,
            json!({"format":"datum/1","features":[
                {"name":"body","op":"prism","polygon":[[0,0],[20,0],[20,10],[0,10]],"z0":0,"z1":5},
                {"name":"drawing","op":"drawing_sheet","inputs":["body"],"standard":"ESKD","format":"A4"}
            ]})
            .to_string(),
        )
        .unwrap();
        let old_book = dir.join("old-book.pdf");
        super::super::write_pdf_files([first.as_path(), second.as_path()], None, Some(&project), &old_book, PdfOverrides::default()).unwrap();
        let old_bytes = fs::read(&old_book).unwrap();

        let first_result = run_extract_drawing(&ExtractDrawingCommand { path: first.clone(), model: None, drawing: None }).unwrap();
        let second_result = run_extract_drawing(&ExtractDrawingCommand { path: second.clone(), model: None, drawing: None }).unwrap();
        let new_book = dir.join("new-book.pdf");
        super::super::write_pdf_files(
            [Path::new(first_result["drawing"].as_str().unwrap()), Path::new(second_result["drawing"].as_str().unwrap())],
            None,
            Some(&project),
            &new_book,
            PdfOverrides::default(),
        )
        .unwrap();
        assert_eq!(fs::read(&new_book).unwrap(), old_bytes, "book PDF changed after extraction");
        let moved = dir.join("Перенесённый проект");
        fs::rename(&project, &moved).unwrap();
        let moved_book = dir.join("moved-book.pdf");
        super::super::write_pdf_files(
            [moved.join("Первая.mdw").as_path(), moved.join("Вторая.mdw").as_path()],
            None,
            Some(&moved),
            &moved_book,
            PdfOverrides::default(),
        )
        .unwrap();
        assert_eq!(fs::read(&moved_book).unwrap(), old_bytes, "book PDF changed after moving the project folder");

        // Repeating the transfer refuses existing outputs and leaves them alone.
        let first_mpt = moved.join("Первая.mpt");
        let first_mdw = moved.join("Первая.mdw");
        let mpt_bytes = fs::read(&first_mpt).unwrap();
        let mdw_bytes = fs::read(&first_mdw).unwrap();
        let error = run_extract_drawing(&ExtractDrawingCommand { path: moved.join("Первая.json"), model: None, drawing: None }).unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(fs::read(&first_mpt).unwrap(), mpt_bytes);
        assert_eq!(fs::read(&first_mdw).unwrap(), mdw_bytes);

        // Only one existing target: no partial pair and no overwrite.
        let partial = moved.join("Частичная.json");
        fs::copy(moved.join("Вторая.json"), &partial).unwrap();
        let existing = moved.join("Частичная.mdw");
        fs::write(&existing, b"keep me").unwrap();
        let error = run_extract_drawing(&ExtractDrawingCommand { path: partial.clone(), model: None, drawing: None }).unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(fs::read(&existing).unwrap(), b"keep me");
        assert!(!moved.join("Частичная.mpt").exists());

        // No sheets, invalid metadata and the source already being the default `.mpt` output are errors.
        let empty = moved.join("Пустая.json");
        fs::write(
            &empty,
            json!({"format":"datum/1","features":[{"name":"body","op":"prism","polygon":[[0,0],[10,0],[10,5],[0,5]],"z0":0,"z1":2}]}).to_string(),
        )
        .unwrap();
        let empty_bytes = fs::read(&empty).unwrap();
        let error = run_extract_drawing(&ExtractDrawingCommand { path: empty.clone(), model: None, drawing: None }).unwrap_err();
        assert!(error.contains("no embedded drawing sheets"), "{error}");
        assert_eq!(fs::read(&empty).unwrap(), empty_bytes);
        assert!(!moved.join("Пустая.mpt").exists() && !moved.join("Пустая.mdw").exists());

        let broken = moved.join("Битая.json");
        fs::write(
            &broken,
            json!({"format":"datum/1","features":[
                {"name":"body","op":"prism","polygon":[[0,0],[10,0],[10,5],[0,5]],"z0":0,"z1":2},
                {"name":"drawing","op":"drawing_sheet","inputs":["body"],"standard":"ESKD","format":"A4",
                 "metadata":{"drawing.fragments":[{"sketch":"missing","origin":[0,0],"scale":1}]}}
            ]})
            .to_string(),
        )
        .unwrap();
        let broken_bytes = fs::read(&broken).unwrap();
        let error = run_extract_drawing(&ExtractDrawingCommand { path: broken.clone(), model: None, drawing: None }).unwrap_err();
        assert!(error.contains("missing") || error.contains("sketch"), "{error}");
        assert_eq!(fs::read(&broken).unwrap(), broken_bytes);
        assert!(!moved.join("Битая.mpt").exists() && !moved.join("Битая.mdw").exists());

        let legacy_named = moved.join("Старый.mpt");
        fs::write(
            &legacy_named,
            json!({"format":"datum/1","features":[
                {"name":"body","op":"prism","polygon":[[0,0],[10,0],[10,5],[0,5]],"z0":0,"z1":2},
                {"name":"drawing","op":"drawing_sheet","inputs":["body"],"standard":"ESKD","format":"A4"}
            ]})
            .to_string(),
        )
        .unwrap();
        let legacy_bytes = fs::read(&legacy_named).unwrap();
        let error = run_extract_drawing(&ExtractDrawingCommand { path: legacy_named.clone(), model: None, drawing: None }).unwrap_err();
        assert!(error.contains("overwrite the source"), "{error}");
        assert_eq!(fs::read(&legacy_named).unwrap(), legacy_bytes);
        let explicit_model = moved.join("Старый-копия.mpt");
        let explicit_drawing = moved.join("Старый-чертёж.mdw");
        let result = run_extract_drawing(&ExtractDrawingCommand {
            path: legacy_named.clone(),
            model: Some(explicit_model.clone()),
            drawing: Some(explicit_drawing.clone()),
        })
        .unwrap();
        assert_eq!(result["model"], json!(explicit_model.display().to_string()));
        assert_eq!(result["drawing"], json!(explicit_drawing.display().to_string()));
        assert_eq!(fs::read(&legacy_named).unwrap(), legacy_bytes);
        assert_eq!(DrawingDocument::open(&explicit_drawing).unwrap().source(), Some(Path::new("Старый-копия.mpt")));
        fs::remove_dir_all(dir).unwrap();
    }
}
