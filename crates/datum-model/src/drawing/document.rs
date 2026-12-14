//! Standalone drawing files (D398). Resolve the source only for calculation.
//! The combined graph is transient and must never be saved as the part.
use std::path::{Component, Path, PathBuf};

use datum_graph::Graph;
use datum_ops::Op;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{add_feature, build_graph, load_graph};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DrawingFile {
    format: String,
    source: Option<PathBuf>,
    sheets: Vec<Map<String, Value>>,
}

/// Build one PDF row from an independent drawing or a legacy model with embedded sheets.
pub fn load_pdf_graph(path: &Path, level: Option<&str>) -> Result<Graph, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // Keep the legacy model path single-pass. Only a drawing needs a second
    // parse, and its file contains no source geometry.
    match build_graph(path, level, &text) {
        Ok(graph) => Ok(graph),
        Err(model_error) => {
            let Ok(drawing) = serde_json::from_str::<DrawingFile>(&text) else {
                return Err(model_error);
            };
            if drawing.format != "datum-drawing/1" {
                return Err(format!("{}: unsupported drawing format {}", path.display(), drawing.format));
            }
            drawing.resolve(path, level).map_err(|e| format!("{}: {e}", path.display()))
        }
    }
}

impl DrawingFile {
    fn resolve(self, path: &Path, level: Option<&str>) -> Result<Graph, String> {
        let Some(source) = self.source else {
            return attach_sheets(Graph::default(), self.sheets);
        };
        if source.as_os_str().is_empty() || source.components().any(|c| matches!(c, Component::Prefix(_) | Component::RootDir)) {
            return Err("expected a relative drawing source".into());
        }
        let source = path.with_file_name(source);
        let graph = load_graph(&source, level)?;
        attach_sheets(graph, self.sheets).map_err(|e| format!("{}: {e}", source.display()))
    }
}

// Source selection is by graph output, independent of the producing operation.
fn attach_sheets(mut graph: Graph, sheets: Vec<Map<String, Value>>) -> Result<Graph, String> {
    if sheets.is_empty() {
        return Err("expected at least one drawing sheet".into());
    }
    if graph.nodes().iter().any(|node| matches!(node.op, Op::DrawingSheet { .. })) {
        return Err("source contains embedded sheets".into());
    }
    for (index, sheet) in sheets.into_iter().enumerate() {
        if sheet.get("op").and_then(Value::as_str) != Some("drawing_sheet") {
            return Err(format!("sheets[{index}]: expected drawing_sheet"));
        }
        add_feature(&mut graph, sheet).map_err(|e| format!("sheets[{index}]: {e}"))?;
    }
    Ok(graph)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use datum_graph::Evaluator;
    use serde_json::json;
    use std::fs;

    #[test]
    fn a_standalone_sheet_needs_no_model() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/standalone.drawing.json");
        let graph = load_pdf_graph(&path, None).unwrap();
        assert_eq!(graph.nodes().len(), 1);
        let evaluation = Evaluator::default().evaluate(&graph);
        let (pages, _) = super::super::document_pages(&graph, &evaluation, None).unwrap();
        assert_eq!(pages.len(), 1);
        assert!(pages[0].body_name.is_none());
    }

    #[test]
    fn sheets_select_independent_outputs_of_one_source() {
        let graph = crate::parse(
            r#"{"format":"datum/1","features":[
            {"name":"base","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":5},
            {"name":"pin","op":"prism","polygon":[[0,0],[4,0],[4,4],[0,4]],"z0":0,"z1":10}
        ]}"#,
        )
        .unwrap();
        let sheets = serde_json::from_value(json!([
            {"name":"one","op":"drawing_sheet","inputs":["base"],"standard":"ESKD","format":"A4"},
            {"name":"two","op":"drawing_sheet","inputs":["one","pin"],"standard":"ESKD","format":"A4"}
        ]))
        .unwrap();
        let graph = attach_sheets(graph, sheets).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let (pages, _) = super::super::document_pages(&graph, &evaluation, None).unwrap();
        assert_eq!(pages.iter().map(|page| page.body_name.as_deref()).collect::<Vec<_>>(), [Some("base"), Some("pin")]);
    }

    #[test]
    fn separate_flange_drawings_preserve_pdf_and_source() {
        let dir = std::env::temp_dir().join(format!("datum-drawing-source-{}", std::process::id()));
        fs::create_dir_all(dir.join("sheets")).unwrap();
        let original = include_str!("../../../../tests/models/drawing-flange.json");
        let mut model: Value = serde_json::from_str(original).unwrap();
        let sheet = model["features"].as_array_mut().unwrap().pop().unwrap();
        let part = dir.join("part.json");
        let legacy = dir.join("legacy.json");
        fs::write(&legacy, original).unwrap();
        let bytes = serde_json::to_vec(&model).unwrap();
        fs::write(&part, &bytes).unwrap();
        let first = dir.join("sheets/first.json");
        let second = dir.join("sheets/second.json");
        let mut drawing = json!({"format":"datum-drawing/1","source":"../part.json","sheets":[sheet]});
        fs::write(&first, drawing.to_string()).unwrap();
        drawing["sheets"][0]["format"] = json!("A3");
        fs::write(&second, drawing.to_string()).unwrap();
        let pdf = |path: &Path| {
            let graph = load_pdf_graph(path, None).unwrap();
            let evaluation = Evaluator::default().evaluate(&graph);
            let output = path.with_extension("pdf");
            assert_eq!(super::super::write_pdf(&graph, &evaluation, None, &output).unwrap(), 1);
            fs::read(output).unwrap()
        };
        assert_eq!(pdf(&first), pdf(&legacy));
        assert_ne!(pdf(&first), pdf(&second));
        assert_eq!(fs::read(&part).unwrap(), bytes);
        for (field, value, reason) in [("op", json!("extrude"), "expected drawing_sheet"), ("inputs", json!(["lost"]), "unknown input")] {
            let mut invalid = drawing.clone();
            invalid["sheets"][0][field] = value;
            fs::write(&second, invalid.to_string()).unwrap();
            assert!(load_pdf_graph(&second, None).unwrap_err().contains(reason));
        }
        fs::rename(&part, dir.join("moved.json")).unwrap();
        assert!(load_pdf_graph(&first, None).unwrap_err().contains("part.json"));
        fs::remove_dir_all(dir).unwrap();
    }
}
