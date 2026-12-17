use super::*;
use mcadr_drawing::sheet::{CellTemplate, TableTemplate, validate_table};
use serde::{Deserialize, Serialize};

pub const TABLE_KEY: &str = "drawing.linked_table";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TableSource {
    Parameters,
    Bends,
    Holes,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkedTable {
    pub template: TableTemplate,
    pub source: TableSource,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, BTreeMap<usize, String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableRow {
    pub key: String,
    pub values: Vec<String>,
}

impl TableSource {
    pub(super) fn rows(
        self,
        graph: &Graph,
        evaluation: &Evaluation,
        values: &BTreeMap<String, Result<f64, ExprError>>,
    ) -> Result<Vec<TableRow>, String> {
        let lookup = |name: &str| values.get(name).cloned().unwrap_or_else(|| Err(ExprError::Unknown(name.into())));
        if self == Self::Parameters {
            return values
                .iter()
                .map(|(name, value)| {
                    Ok(TableRow { key: name.clone(), values: vec![name.clone(), value.as_ref().map_err(|e| e.to_string())?.to_string()] })
                })
                .collect();
        }
        let mut rows = Vec::new();
        for (ix, node) in graph.nodes().iter().enumerate() {
            let label = || node.title.as_ref().unwrap_or(&node.name).clone();
            match (self, &node.op) {
                (Self::Bends, Op::Bend { angle, radius, .. } | Op::Flange { angle, radius, .. }) => {
                    if node.enabled.resolve(&lookup).map_err(|e| e.to_string())? == 0.0 {
                        continue;
                    }
                    evaluation.results[ix].as_ref().map_err(|e| e.to_string())?;
                    let angle = angle.resolve(&lookup).map_err(|e| e.to_string())?;
                    let radius = radius.as_ref().map(|r| r.resolve(&lookup)).transpose().map_err(|e| e.to_string())?;
                    rows.push(TableRow {
                        key: node.name.clone(),
                        values: vec![label(), angle.to_string(), radius.map(|r| r.to_string()).unwrap_or_default()],
                    });
                }
                (Self::Holes, Op::Extrude { mode: mcadr_ops::Mode::Cut, .. }) => {
                    if node.enabled.resolve(&lookup).map_err(|e| e.to_string())? == 0.0 {
                        continue;
                    }
                    evaluation.results[ix].as_ref().map_err(|e| e.to_string())?;
                    let Some(&sketch) = node.inputs.get(1) else { continue };
                    let Feature::Sketch(placed) = evaluation.results[sketch as usize].as_ref().map_err(|e| e.to_string())?.as_ref() else { continue };
                    for (name, circle) in &placed.circles {
                        if circle.construction {
                            continue;
                        }
                        let center = placed.solved.points.get(&circle.center).ok_or_else(|| format!("Missing center of {name}"))?;
                        let diameter = circle.diameter.resolve(&lookup).map_err(|e| e.to_string())?;
                        rows.push(TableRow {
                            key: serde_json::json!([node.name, name]).to_string(),
                            values: vec![label(), name.clone(), diameter.to_string(), center.x.to_string(), center.y.to_string()],
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(rows)
    }
}

impl LinkedTable {
    pub(super) fn fill(&self, rows: &[TableRow]) -> Result<TableTemplate, String> {
        let t = &self.template;
        validate_table("linked", t).map_err(|e| e.to_string())?;
        let h = t.header_rows;
        let cols = t.columns_mm.len();
        let height = *t.rows_mm.get(h).ok_or("Missing data row below table header")?;
        if t.cells.iter().any(|c| if c.row < h { c.row + c.row_span > h } else { c.row == h && (c.row_span != 1 || c.col_span != 1) }) {
            return Err("Linked table needs unmerged data cells below the header".into());
        }
        if self.overrides.values().any(|row| row.keys().any(|&col| col >= cols)) {
            return Err("Override outside table columns".into());
        }
        let mut filled = t.clone();
        filled.rows_mm.truncate(h);
        filled.cells.retain(|c| c.row < h);
        filled.thin_h.retain(|r| r.row <= h);
        filled.thin_v.retain(|r| r.row_start <= h);
        let count = rows.len().max(1);
        for rule in &mut filled.thin_v {
            if rule.row_end > h {
                rule.row_end = h + count
            }
        }
        let mut cells: Vec<_> = (0..cols).map(|col| CellTemplate::empty(h, col)).collect();
        for cell in t.cells.iter().filter(|c| c.row == h) {
            cells[cell.col] = cell.clone();
            cells[cell.col].rich = None;
            cells[cell.col].text.clear();
        }
        filled.cells.reserve(count * cols);
        for i in 0..count {
            filled.rows_mm.push(height);
            let row = rows.get(i);
            let edits = row.and_then(|r| self.overrides.get(&r.key));
            for mut cell in cells.iter().cloned() {
                cell.row = h + i;
                cell.text = edits.and_then(|m| m.get(&cell.col)).or_else(|| row.and_then(|r| r.values.get(cell.col))).cloned().unwrap_or_default();
                filled.cells.push(cell);
            }
            for rule in t.thin_h.iter().filter(|r| r.row == h + 1) {
                filled.thin_h.push(mcadr_drawing::sheet::ThinHorizontal { row: h + i + 1, ..*rule });
            }
        }
        Ok(filled)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use mcadr_graph::Evaluator;
    use serde_json::json;

    #[test]
    fn linked_data_uses_evaluated_features() {
        for (model, source, expected) in [
            (include_str!("../../../../tests/models/bend.json"), TableSource::Bends, "bend1"),
            (include_str!("../../../../tests/models/projected_hole.json"), TableSource::Holes, "drilled"),
        ] {
            let graph = crate::parse(model).unwrap();
            let evaluation = Evaluator::default().evaluate(&graph);
            let rows = source.rows(&graph, &evaluation, &parameter_values(graph.parameters())).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].values[0], expected);
            if source == TableSource::Holes {
                assert_eq!(rows[0].values[1], "hole");
            }
        }
    }

    #[test]
    fn linked_pages_follow_the_accepted_pagination_and_continuation_form() {
        let mut standard = load_standard("ESKD", None).unwrap();
        let parent = json!(standard);
        standard.name = "Company".into();
        standard.table_pagination.max_height_mm = Some(24.0);
        standard.table_pagination.max_body_rows = Some(2);
        standard.table_pagination.repeat_header = false;
        standard.table_pagination.continuation_title_block = "form2".into();
        let company = edited_standard(&parent, standard).unwrap();
        let dir = std::env::temp_dir().join(format!("datum-pagination-{}", std::process::id()));
        library::save_drawing_settings(&company, None, Some(&dir)).unwrap();
        let snapshot = load_standard("Company", Some(&dir)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();

        let parameters: BTreeMap<_, _> = (0..5).map(|i| (format!("p{i}"), i)).collect();
        let table: Value = serde_json::from_str(include_str!("../../../../library/table/parameters.json")).unwrap();
        let model = json!({"format":"datum/1","parameters":parameters,"features":[{
            "name":"data","op":"drawing_sheet","standard":"Company","format":"A4","title_block":"form2a",
            "metadata":{(STANDARD_KEY):snapshot,(TABLE_KEY):{"source":"parameters","template":table["table"]}}
        }]});
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
        // A 12 mm header leaves room for one 8 mm row, then the row limit wins.
        assert_eq!(pages.len(), 3);
        for (i, expected) in [vec!["p0"], vec!["p1", "p2"], vec!["p3", "p4"]].into_iter().enumerate() {
            let texts = &pages[i].sheet.texts;
            assert_eq!(texts.iter().any(|t| t.text == "Параметр"), i == 0);
            assert_eq!(texts.iter().any(|t| t.text == "Разраб."), i != 0);
            let rows: Vec<_> = texts.iter().map(|t| t.text.as_str()).filter(|s| s.starts_with('p')).collect();
            assert_eq!(rows, expected);
        }
    }

    #[test]
    fn linked_pages_rebuild_save_reopen_and_export() {
        let dir = std::env::temp_dir().join(format!("datum-linked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model.json");
        let pdf = dir.join("table.pdf");
        let parameters: BTreeMap<_, _> = (0..60).map(|i| (format!("p{i:02}"), i)).collect();
        let model = json!({"format":"datum/1","parameters":parameters,"features":[
            {"name":"data","op":"drawing_sheet","standard":"ESKD","format":"A4","title_block":"form1"},
            {"name":"last","op":"drawing_sheet","standard":"ESKD","format":"A4","properties":{"title":"Крышка"},
             "metadata":{(TECHNICAL_REQUIREMENTS_KEY):["{title} ±0,2","Ø10"]}}
        ]});
        std::fs::write(&path, model.to_string()).unwrap();
        let template: Value = serde_json::from_str(include_str!("../../../../library/table/parameters.json")).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &json!({"path":path})).unwrap();
        let mut command = json!({"sheet":"data","table":{"source":"parameters","template":template["table"],"overrides":{"p24":{"1":"ручное"}}}});
        session.execute("set_sheet_table", &command).unwrap();
        for (name, value) in [("p24", 777), ("p25", 888), ("a", 999)] {
            session.execute("set_parameter", &json!({"name":name,"value":value})).unwrap();
        }
        session.execute("save", &json!({})).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &json!({"path":path})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let (last, tables) = pages.split_last().unwrap();
        assert!(tables.len() >= 3);
        assert!(last.sheet.texts.iter().any(|t| t.text == "1 Крышка ±0,2"));
        assert!(tables.iter().all(|p| p.sheet.texts.iter().any(|t| t.text == "Параметр")));
        assert!(tables[0].sheet.texts.iter().any(|t| t.text == pages.len().to_string()));
        let text: Vec<_> = tables.iter().flat_map(|p| p.sheet.texts.iter().map(|t| t.text.as_str())).collect();
        assert!(text.windows(2).any(|w| w == ["p24", "ручное"]));
        assert!(text.windows(2).any(|w| w == ["p25", "888"]));
        assert_eq!(session.execute("export_pdf", &json!({"path":pdf})).unwrap()["pages"], pages.len());
        command["table"]["template"]["columns_mm"][0] = json!(999);
        assert!(session.execute("set_sheet_table", &command).is_err());
        assert_eq!(session.drawing_pages().unwrap().0.len(), pages.len());
        session.execute("set_sheet_table", &json!({"sheet":"data","table":null})).unwrap();
        assert_eq!(session.drawing_pages().unwrap().0.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
