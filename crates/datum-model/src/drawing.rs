//! Drawing sheet resolution from a document graph, library standard templates and project
//! properties (D378, D379).

use std::collections::BTreeMap;
use std::path::Path;

use datum_drawing::font::FontStore;
use datum_drawing::sheet::{Orientation, SheetLayout, SheetSpec, StandardTemplate, layout_sheet, merge_properties};
use datum_graph::Graph;
use datum_ops::{DrawingOrientation, Op};
use serde_json::Value;

use crate::{library, workspace};

/// Loads a drawing standard template by `name` (e.g. `"ESKD"`) from the `library/drawing` cascade
/// (project → program → built-in).
pub fn load_standard(name: &str, project: Option<&Path>) -> Result<StandardTemplate, String> {
    let lib = library::load("drawing", project);
    let entry = lib.one(name)?;
    let tpl: StandardTemplate = serde_json::from_value(entry.element.clone()).map_err(|e| format!("drawing standard `{name}`: {e}"))?;
    tpl.validate().map_err(|e| format!("drawing standard `{name}`: {e}"))?;
    Ok(tpl)
}

/// Reads project-level drawing/document properties from `<project>/datum-project.json` under the
/// optional `"properties"` object. Nested JSON objects are flattened with `.` separators (so
/// `{"roles": {"developer": "Симанов"}}` yields `"roles.developer": "Симанов"`).
pub fn project_properties(project: Option<&Path>) -> Result<BTreeMap<String, String>, String> {
    let Some(root) = project else {
        return Ok(BTreeMap::new());
    };
    let file = root.join(workspace::PROJECT_FILE);
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Ok(BTreeMap::new());
    };
    let project_json: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut out = BTreeMap::new();
    if let Some(obj) = project_json.get("properties").and_then(Value::as_object) {
        flatten_properties("", obj, &mut out);
    }
    Ok(out)
}

fn flatten_properties(prefix: &str, obj: &serde_json::Map<String, Value>, out: &mut BTreeMap<String, String>) {
    for (k, v) in obj {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            Value::String(s) => {
                out.insert(key, s.clone());
            }
            Value::Number(n) => {
                out.insert(key, n.to_string());
            }
            Value::Bool(b) => {
                out.insert(key, b.to_string());
            }
            Value::Object(map) => flatten_properties(&key, map, out),
            Value::Null | Value::Array(_) => {}
        }
    }
}

/// Lays out all enabled `Op::DrawingSheet` nodes in `graph` along the horizontal X canvas (D379).
///
/// Property cascade for each sheet (later wins):
/// 1. Project properties (`datum-project.json` `"properties"`)
/// 2. Document / model properties (`doc_props`, e.g. computed `mass`, `material`, `designation`)
/// 3. Automatic sheet numbering (`sheet` = 1-based index, `sheets` = total count)
/// 4. Per-sheet `properties` on the `Op::DrawingSheet` node
pub fn layout_graph_sheets(
    graph: &Graph,
    project: Option<&Path>,
    doc_props: &BTreeMap<String, String>,
    fonts: &FontStore,
) -> Result<Vec<(String, SheetLayout)>, String> {
    let proj_props = project_properties(project)?;
    let sheet_nodes: Vec<_> =
        graph.nodes().iter().filter(|n| matches!(n.op, Op::DrawingSheet { .. }) && n.enabled.value().unwrap_or(1.0) != 0.0).collect();

    let total = sheet_nodes.len();
    let mut templates: BTreeMap<String, StandardTemplate> = BTreeMap::new();
    let mut out = Vec::with_capacity(total);
    let mut cursor_x = 0.0;

    for (idx, node) in sheet_nodes.iter().enumerate() {
        let Op::DrawingSheet { standard, format, orientation, title_block, gap_mm, properties } = &node.op else {
            continue;
        };
        if !templates.contains_key(standard) {
            let loaded = load_standard(standard, project)?;
            templates.insert(standard.clone(), loaded);
        }
        let Some(template) = templates.get(standard) else {
            return Err(format!("drawing standard `{standard}` not loaded"));
        };
        let auto_props = BTreeMap::from([("sheet".to_string(), (idx + 1).to_string()), ("sheets".to_string(), total.to_string())]);
        let merged = merge_properties(&[&proj_props, doc_props, &auto_props]);
        let spec = SheetSpec {
            format: format.clone(),
            orientation: orientation.map(|o| match o {
                DrawingOrientation::Portrait => Orientation::Portrait,
                DrawingOrientation::Landscape => Orientation::Landscape,
            }),
            title_block: title_block.clone(),
            gap_mm: *gap_mm,
            properties: properties.clone(),
        };
        let laid = layout_sheet(template, &spec, &merged, fonts, cursor_x).map_err(|e| format!("sheet `{}`: {e}", node.name))?;
        let gap = spec.gap_mm.unwrap_or(template.chain_gap_mm);
        cursor_x += laid.size_mm[0];
        if idx + 1 < total {
            cursor_x += gap;
        }
        out.push((node.name.clone(), laid));
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use datum_graph::Evaluator;

    use super::*;

    fn repo_fonts() -> FontStore {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        FontStore::load_dirs(&[root.join("fonts")]).unwrap()
    }

    #[test]
    fn parses_evaluates_and_lays_out_chained_drawing_sheets_in_graph() {
        let json = r#"{
          "format": "datum/1",
          "features": [
            {
              "name": "sheet1",
              "op": "drawing_sheet",
              "standard": "ESKD",
              "format": "A4",
              "title_block": "form1",
              "properties": { "scale": "1:1" }
            },
            {
              "name": "sheet2",
              "op": "drawing_sheet",
              "inputs": ["sheet1"],
              "standard": "ESKD",
              "format": "A3",
              "title_block": "form2a"
            }
          ]
        }"#;
        let graph = crate::parse(json).unwrap();
        let eval = Evaluator::default().evaluate(&graph);
        assert!(eval.results.iter().all(Result::is_ok));
        assert!(graph.finals().is_empty());

        let doc_props = BTreeMap::from([
            ("designation".into(), "ДТМ.001.001".into()),
            ("title".into(), "Пластина".into()),
            ("material".into(), "Лист [Б-ПН-2,0 ГОСТ 19903-2015 | 08пс ГОСТ 16523-97]".into()),
            ("mass".into(), "0,42".into()),
        ]);
        let fonts = repo_fonts();
        let laid = layout_graph_sheets(&graph, None, &doc_props, &fonts).unwrap();
        assert_eq!(laid.len(), 2);
        assert_eq!(laid[0].0, "sheet1");
        assert_eq!(laid[0].1.size_mm, [210.0, 297.0]);
        assert_eq!(laid[0].1.origin_x_mm, 0.0);
        assert!(laid[0].1.texts.iter().any(|t| t.text == "Лист 1"));
        assert!(laid[0].1.texts.iter().any(|t| t.text == "Листов 2"));
        assert!(laid[0].1.texts.iter().any(|t| t.text == "1:1"));

        assert_eq!(laid[1].0, "sheet2");
        assert_eq!(laid[1].1.size_mm, [420.0, 297.0]);
        assert_eq!(laid[1].1.origin_x_mm, 230.0);
        assert!(laid[1].1.texts.iter().any(|t| t.text == "2"));

        // Round-trip through to_json -> parse preserves drawing_sheet nodes identically.
        let roundtrip = crate::parse(&crate::to_json(&graph)).unwrap();
        assert_eq!(graph, roundtrip);
    }
}
