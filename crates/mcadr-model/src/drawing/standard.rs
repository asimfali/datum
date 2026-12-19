//! A derived standard carries its accepted parent, independent of library changes.
use mcadr_drawing::sheet::{StandardTemplate, TableTemplate};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Derived {
    name: String,
    parent: Parent,
    overrides: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Parent {
    template: Value,
    ancestors: Vec<String>,
    revision: String,
}

fn revision(template: &Value, ancestors: &[String]) -> Result<String, String> {
    Ok(blake3::hash(&serde_json::to_vec(&(template, ancestors)).map_err(|e| e.to_string())?).to_hex().to_string())
}

fn overlay(base: &mut Value, changes: &Value) {
    if let (Some(map), Some(fields)) = (base.as_object_mut(), changes.as_object()) {
        for (key, value) in fields {
            overlay(map.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *base = changes.clone();
    }
}

fn difference(base: &Value, edited: &Value) -> Option<Value> {
    if base == edited {
        return None;
    }
    if let (Some(old), Some(new)) = (base.as_object(), edited.as_object()) {
        let fields = new.iter().filter_map(|(k, v)| difference(old.get(k).unwrap_or(&Value::Null), v).map(|diff| (k.clone(), diff))).collect();
        return Some(Value::Object(fields));
    }
    Some(edited.clone())
}

fn validated(value: Value) -> Result<StandardTemplate, String> {
    let template: StandardTemplate = serde_json::from_value(value).map_err(|e| e.to_string())?;
    template.validate().map_err(|e| e.to_string())?;
    Ok(template)
}

pub fn resolve_standard(element: &Value) -> Result<StandardTemplate, String> {
    if element.get("parent").is_none() {
        return validated(element.clone());
    }
    let Derived { name, parent, overrides } = serde_json::from_value(element.clone()).map_err(|e| format!("invalid parent or overrides: {e}"))?;
    let mut template = parent.template;
    if revision(&template, &parent.ancestors)? != parent.revision {
        return Err(format!("unavailable parent revision for `{name}`"));
    }
    let original = validated(template.clone())?;
    let mut seen = BTreeSet::new();
    for item in parent.ancestors.iter().chain([&original.name, &name]) {
        if item.trim().is_empty() || !seen.insert(item) {
            return Err(format!("invalid or cyclic drawing standard ancestry at `{item}`"));
        }
    }
    if !overrides.is_object() || overrides.get("name").is_some() {
        return Err("expected standard field overrides without a name".into());
    }
    overlay(&mut template, &overrides);
    template["name"] = json!(name);
    validated(template)
}

fn accepted_parent(element: &Value, current: StandardTemplate) -> Result<Value, String> {
    let mut ancestors = Vec::new();
    if let Some(parent) = element.get("parent") {
        let accepted: Parent = serde_json::from_value(parent.clone()).map_err(|e| e.to_string())?;
        ancestors = accepted.ancestors;
        ancestors.push(accepted.template["name"].as_str().ok_or("missing parent name")?.to_owned());
    }
    let template = json!(current);
    Ok(json!({"revision":revision(&template,&ancestors)?, "template":template, "ancestors":ancestors}))
}

/// Compare a stored snapshot with a fully resolved standard. Older snapshots
/// may omit fields which now have defaults. Keep the original bytes for revision checks.
pub(crate) fn changes(before: &Value, after: &Value) -> Result<Vec<String>, String> {
    if before == after {
        return Ok(Vec::new());
    }
    Ok(field_changes(&json!(resolve_standard(before)?), after))
}

fn field_changes(before: &Value, after: &Value) -> Vec<String> {
    fn visit(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
        if a == b {
            return;
        }
        match (a, b) {
            (Value::Object(left), Value::Object(right)) => {
                for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
                    let field = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                    visit(&field, &a[key], &b[key], out);
                }
            }
            (Value::Array(left), Value::Array(right)) => {
                for index in 0..left.len().max(right.len()) {
                    visit(&format!("{path}[{index}]"), &a[index], &b[index], out);
                }
            }
            _ => {
                let display = |v: &Value| match v {
                    Value::Null => "—".to_string(),
                    Value::Object(_) => "{…}".into(),
                    Value::Array(items) => format!("[{}]", items.len()),
                    _ => v.to_string(),
                };
                out.push(format!("{path}  {} → {}", display(a), display(b)));
            }
        }
    }
    let mut out = Vec::new();
    visit("", before, after, &mut out);
    out
}

/// Preview a parent replacement without changing the accepted overrides.
pub fn updated_parent(element: &Value, library: &crate::library::Library) -> Result<Option<(Value, Vec<String>)>, String> {
    let Some(previous) = element.get("parent") else { return Ok(None) };
    let name = previous["template"]["name"].as_str().ok_or("missing parent name")?;
    let source = &library.one(name)?.element;
    let next = accepted_parent(source, resolve_standard(source)?)?;
    if next == *previous {
        return Ok(None);
    }
    let mut fields = changes(&previous["template"], &next["template"])?;
    if fields.is_empty() {
        fields = field_changes(&previous["ancestors"], &next["ancestors"]);
        if fields.is_empty() {
            return Ok(None);
        }
    }
    let mut updated = element.clone();
    updated["parent"] = next;
    resolve_standard(&updated)?;
    Ok(Some((updated, fields)))
}

/// A new name derives from the selected standard. Editing in place keeps its accepted parent.
pub fn edited_standard(element: &Value, edited: StandardTemplate) -> Result<Value, String> {
    let current = resolve_standard(element)?;
    let mut value = json!(edited);
    let parent = if edited.name == current.name {
        let Some(parent) = element.get("parent") else { return Ok(value) };
        parent.clone()
    } else {
        accepted_parent(element, current)?
    };
    value["name"] = parent["template"]["name"].clone();
    // An older accepted template may omit settings that now have defaults.
    let base = json!(validated(parent["template"].clone())?);
    let changes = difference(&base, &value).unwrap_or_else(|| json!({}));
    let result = json!({"name":edited.name,"parent":parent,"overrides":changes});
    if resolve_standard(&result)? != edited {
        return Err("cannot remove inherited standard fields".into());
    }
    Ok(result)
}

/// Origin of a single parameter or table in a standard template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueOrigin {
    Root(String),
    Overridden,
    Inherited(String),
}

/// Tracks where each parameter of an edited standard comes from along its inheritance chain.
#[derive(Clone, Debug)]
pub struct StandardProvenance {
    root_name: String,
    base_template: Option<StandardTemplate>,
    base_json: Option<Value>,
    ancestors: Vec<String>,
    ancestor_jsons: BTreeMap<String, Value>,
}

impl StandardProvenance {
    pub fn new(element: &Value, derive_new: bool, library: &crate::library::Library) -> Result<Self, String> {
        let (root_name, base_template, base_json, ancestors) = if derive_new {
            let resolved = resolve_standard(element)?;
            let mut ancestors = Vec::new();
            if let Some(parent) = element.get("parent") {
                let accepted: Parent = serde_json::from_value(parent.clone()).map_err(|e| e.to_string())?;
                ancestors = accepted.ancestors;
                ancestors.push(accepted.template["name"].as_str().ok_or("missing parent name")?.to_owned());
            }
            ancestors.push(resolved.name.clone());
            let root = ancestors.first().cloned().unwrap_or_default();
            let base_json = json!(&resolved);
            (root, Some(resolved), Some(base_json), ancestors)
        } else if let Some(parent) = element.get("parent") {
            let accepted: Parent = serde_json::from_value(parent.clone()).map_err(|e| e.to_string())?;
            let base = validated(accepted.template)?;
            let mut ancestors = accepted.ancestors;
            ancestors.push(base.name.clone());
            let root = ancestors.first().cloned().unwrap_or_default();
            let base_json = json!(&base);
            (root, Some(base), Some(base_json), ancestors)
        } else {
            let resolved = resolve_standard(element)?;
            (resolved.name, None, None, Vec::new())
        };

        let mut ancestor_jsons = BTreeMap::new();
        for name in &ancestors {
            if let Ok(entry) = library.one(name)
                && let Ok(resolved) = resolve_standard(&entry.element)
            {
                ancestor_jsons.insert(name.clone(), json!(resolved));
            }
        }

        Ok(Self { root_name, base_template, base_json, ancestors, ancestor_jsons })
    }

    pub fn base_template(&self) -> Option<&StandardTemplate> {
        self.base_template.as_ref()
    }

    pub fn ancestors(&self) -> &[String] {
        &self.ancestors
    }

    pub fn origin(&self, path: &[&str], current: &Value) -> ValueOrigin {
        let Some(base_json) = &self.base_json else {
            return ValueOrigin::Root(self.root_name.clone());
        };
        if lookup_value(base_json, path) != Some(current) {
            return ValueOrigin::Overridden;
        }
        let mut source = self.ancestors.last().cloned().unwrap_or_else(|| self.root_name.clone());
        for ancestor in self.ancestors.iter().rev().skip(1) {
            let Some(ancestor_json) = self.ancestor_jsons.get(ancestor) else {
                break;
            };
            if lookup_value(ancestor_json, path) == Some(current) {
                source = ancestor.clone();
            } else {
                break;
            }
        }
        ValueOrigin::Inherited(source)
    }

    pub fn is_overridden(&self, path: &[&str], current: &Value) -> bool {
        self.origin(path, current) == ValueOrigin::Overridden
    }

    pub fn table_origin(&self, section: &str, name: &str, current: &TableTemplate) -> ValueOrigin {
        let Some(base) = &self.base_template else {
            return ValueOrigin::Root(self.root_name.clone());
        };
        let base_table = match section {
            "title_blocks" => base.title_blocks.get(name),
            "tables" => base.tables.get(name),
            _ => None,
        };
        if base_table != Some(current) {
            return ValueOrigin::Overridden;
        }
        self.origin(&[section, name], &json!(current))
    }
}

fn lookup_value<'a>(mut value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    for segment in path {
        value = value.get(*segment)?;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{drawing::load_standard, library};

    #[test]
    fn old_parent_defaults_stay_inherited_when_editing_pagination() {
        let mut template = json!(load_standard("ESKD", None).unwrap());
        template.as_object_mut().unwrap().remove("table_pagination");
        template.as_object_mut().unwrap().remove("leaders");
        template["dimensions"]
            .as_object_mut()
            .unwrap()
            .retain(|key, _| matches!(key.as_str(), "bold" | "arrow_length_mm" | "arrow_width_mm" | "arrow"));
        let parent = json!({"template":template, "ancestors":[], "revision":revision(&template, &[]).unwrap()});
        let old = json!({"name":"Company","parent":parent,"overrides":{}});
        let mut draft = resolve_standard(&old).unwrap();
        assert_eq!(draft.table_pagination, Default::default());
        assert_eq!(draft.leaders, Default::default());
        assert!(updated_parent(&old, &library::load("drawing", None)).unwrap().is_none());
        draft.table_pagination.max_body_rows = Some(12);
        let mut next = json!(draft);
        next["name"] = json!("ESKD");
        assert_eq!(changes(&template, &next).unwrap(), ["table_pagination.max_body_rows  — → 12"]);
        let company = edited_standard(&old, draft).unwrap();
        assert_eq!(company["parent"], parent);
        assert_eq!(company["overrides"], json!({"table_pagination":{"max_body_rows":12}}));
        let mut department = resolve_standard(&company).unwrap();
        department.name = "Department".into();
        department.table_pagination.max_body_rows = None;
        let child = edited_standard(&company, department).unwrap();
        assert_eq!(child["overrides"], json!({"table_pagination":{"max_body_rows":null}}));
        assert_eq!(resolve_standard(&child).unwrap().table_pagination, Default::default());
    }

    #[test]
    fn accepted_parent_is_portable_and_overrides_are_sparse() {
        let root = std::env::temp_dir().join(format!("datum-inheritance-{}", std::process::id()));
        let project = Some(root.as_path());
        let original = load_standard("ESKD", None).unwrap();
        let mut edited = original.clone();
        edited.name = "Company".into();
        edited.strokes_mm.thick = 0.83;
        let company = edited_standard(&json!(original), edited.clone()).unwrap();
        assert_eq!(company["overrides"], json!({"strokes_mm":{"thick":0.83}}));
        let path = library::save_drawing_settings(&company, None, project).unwrap();
        edited.name = "Department".into();
        edited.dimensions.bold = !edited.dimensions.bold;
        let department = edited_standard(&company, edited.clone()).unwrap();
        let dept_path = library::save_drawing_settings(&department, None, project).unwrap();
        edited.name = "Project".into();
        edited.strokes_mm.thin = 0.17;
        let derived = edited_standard(&department, edited.clone()).unwrap();
        library::save_drawing_settings(&derived, None, project).unwrap();
        let mut changed = company.clone();
        changed["overrides"]["strokes_mm"]["thick"] = json!(0.91);
        assert_eq!(path, root.join("library/drawing/Company/standard.json"));
        assert!(path.with_file_name("parent").join("frame.json").is_file());
        assert!(dept_path.with_file_name("dimensions.json").is_file());
        let entries = library::load("drawing", project);
        library::save_drawing_settings(&changed, Some(entries.one("Company").unwrap()), project).unwrap();
        assert_eq!(load_standard("Company", project).unwrap().strokes_mm.thick, 0.91);
        assert_eq!(load_standard("Department", project).unwrap().strokes_mm.thick, 0.83);
        std::fs::remove_dir_all(dept_path.parent().unwrap()).unwrap();
        assert_eq!(load_standard("Project", project).unwrap(), edited);
        edited.strokes_mm.thin = original.strokes_mm.thin;
        let reset = edited_standard(&derived, edited.clone()).unwrap();
        assert_eq!(reset["overrides"], json!({}));
        let lib = library::load("drawing", project);
        library::save_drawing_settings(&reset, Some(lib.one("Project").unwrap()), project).unwrap();
        assert_eq!(load_standard("Project", project).unwrap(), edited);
        edited.name = "Company".into();
        assert!(edited_standard(&derived, edited).unwrap_err().contains("cyclic"));
        let mut broken = derived;
        broken["parent"]["template"]["strokes_mm"]["thin"] = json!(0.12);
        assert!(resolve_standard(&broken).unwrap_err().contains("revision"));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn legacy_company_file_moves_to_a_bundle_with_separate_forms_and_tables() {
        let root = std::env::temp_dir().join(format!("datum-company-folder-{}", std::process::id()));
        let project = Some(root.as_path());
        let original = load_standard("ESKD", None).unwrap();
        let mut edited = original.clone();
        edited.name = "СТП".into();
        let legacy = edited_standard(&json!(original), edited.clone()).unwrap();
        let old = root.join("library/drawing/СТП.json");
        library::write(&old, &legacy).unwrap();
        let lib = library::load("drawing", project);
        let entry = lib.one("СТП").unwrap();
        edited.title_blocks.get_mut("form1").unwrap().cells[0].text = "Изменено".into();
        edited.tables.insert("Шапка".into(), original.title_blocks["form1"].clone());
        let changed = edited_standard(&entry.element, edited.clone()).unwrap();
        let path = library::save_drawing_settings(&changed, Some(entry), project).unwrap();
        let folder = path.parent().unwrap();
        assert!(!old.exists());
        assert!(folder.join("original.json.bak").is_file());
        let manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(manifest["parent"]["template"], "parent/standard.json");
        assert_eq!(manifest["overrides"]["title_blocks"]["form1"], "title-0-form1.json");
        assert_eq!(manifest["overrides"]["tables"]["Шапка"], "table-0-Шапка.json");
        assert_eq!(load_standard("СТП", project).unwrap(), edited);
        let table = folder.join("table-0-Шапка.json");
        let mut custom = edited.tables["Шапка"].clone();
        custom.cells[0].text = "Новая шапка".into();
        library::write(&table, &json!(custom)).unwrap();
        assert_eq!(load_standard("СТП", project).unwrap().tables["Шапка"], custom);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn sheets_accept_revisions_independently_and_export_without_the_library() {
        let root = std::env::temp_dir().join(format!("datum-standard-updates-{}", std::process::id()));
        let project = Some(root.as_path());
        let mut parent = load_standard("ESKD", None).unwrap();
        parent.name = "Plant".into();
        parent.strokes_mm.thick = 0.72;
        library::save_drawing_settings(&json!(parent), None, project).unwrap();
        let mut child = parent.clone();
        child.name = "Shop".into();
        child.strokes_mm.thin = 0.17;
        let derived = edited_standard(&json!(parent), child.clone()).unwrap();
        library::save_drawing_settings(&derived, None, project).unwrap();
        let mut s = crate::Session::default();
        let input = root.join("legacy.json");
        let saved = root.join("release.json");
        let pdf = root.join("drawing.pdf");
        let export = |s: &mut crate::Session| {
            s.execute("export_pdf", &json!({"path":pdf})).unwrap();
            std::fs::read(&pdf).unwrap()
        };
        let legacy = json!({"format":"datum/1","features":[{"op":"drawing_sheet","name":"first","standard":"Shop","format":"A4"}]});
        library::write(&input, &legacy).unwrap();
        s.execute("open", &json!({"path":input,"project":root})).unwrap();
        s.execute("add", &json!({"op":"drawing_sheet","name":"second","standard":"Shop","format":"A4"})).unwrap();
        s.execute("save", &json!({"path":saved})).unwrap();
        let released = std::fs::read(&saved).unwrap();
        let old = export(&mut s);

        let lib = library::load("drawing", project);
        parent.strokes_mm.thick = 0.94;
        parent.strokes_mm.thin = 0.31;
        library::save_drawing_settings(&json!(parent), Some(lib.one("Plant").unwrap()), project).unwrap();
        assert_eq!(load_standard("Shop", project).unwrap(), child);
        let lib = library::load("drawing", project);
        let entry = lib.one("Shop").unwrap();
        let (updated, diff) = updated_parent(&entry.element, &lib).unwrap().unwrap();
        assert!(diff.iter().any(|line| line.contains("strokes_mm.thick")));
        library::save_drawing_settings(&updated, Some(entry), project).unwrap();
        child.strokes_mm.thick = 0.94;
        assert_eq!(load_standard("Shop", project).unwrap(), child);
        assert_eq!(old, export(&mut s));
        let (pages, _) = s.drawing_pages().unwrap();
        assert_eq!(pages[0].standard_changes.as_ref().unwrap(), &["strokes_mm.thick  0.72 → 0.94"]);
        s.execute("update_sheet_standard", &json!({"sheet":"first"})).unwrap();
        let (pages, _) = s.drawing_pages().unwrap();
        assert!(pages[0].standard_changes.as_ref().unwrap().is_empty());
        assert_eq!(pages[1].standard_changes.as_ref().unwrap().len(), 1);
        assert_ne!(old, export(&mut s));
        s.execute("undo", &json!({})).unwrap();
        assert_eq!(old, export(&mut s));
        s.execute("update_sheet_standard", &json!({"sheet":"second","standard":"Plant"})).unwrap();
        let (pages, _) = s.drawing_pages().unwrap();
        assert_eq!(pages[1].standard_name, "Plant");
        assert_eq!(pages[0].standard_name, "Shop");
        assert_eq!(std::fs::read(&saved).unwrap(), released);

        std::fs::rename(root.join("library"), root.join("offline")).unwrap();
        s.execute("open", &json!({"path":saved})).unwrap();
        assert!(s.drawing_pages().unwrap().0[0].standard_changes.is_err());
        assert!(s.execute("update_sheet_standard", &json!({"sheet":"first"})).is_err());
        assert_eq!(old, export(&mut s));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn provenance_tracks_origin_across_multi_level_inheritance() {
        let root = std::env::temp_dir().join(format!("datum-provenance-{}", std::process::id()));
        let project = Some(root.as_path());
        let eskd = load_standard("ESKD", None).unwrap();

        let mut company = eskd.clone();
        company.name = "Company".into();
        company.strokes_mm.thick = 0.85;
        let company_val = edited_standard(&json!(eskd), company.clone()).unwrap();
        library::save_drawing_settings(&company_val, None, project).unwrap();

        let mut dept = company.clone();
        dept.name = "Department".into();
        dept.dimensions.bold = !eskd.dimensions.bold;
        let dept_val = edited_standard(&company_val, dept.clone()).unwrap();
        let dept_path = library::save_drawing_settings(&dept_val, None, project).unwrap();

        let lib = library::load("drawing", project);

        let eskd_entry = lib.one("ESKD").unwrap();
        let eskd_root_prov = StandardProvenance::new(&eskd_entry.element, false, &lib).unwrap();
        assert_eq!(eskd_root_prov.origin(&["strokes_mm", "thick"], &json!(eskd.strokes_mm.thick)), ValueOrigin::Root("ESKD".into()));

        let eskd_derive_prov = StandardProvenance::new(&eskd_entry.element, true, &lib).unwrap();
        assert_eq!(eskd_derive_prov.origin(&["strokes_mm", "thick"], &json!(eskd.strokes_mm.thick)), ValueOrigin::Inherited("ESKD".into()));
        assert_eq!(eskd_derive_prov.origin(&["strokes_mm", "thick"], &json!(0.99)), ValueOrigin::Overridden);

        let dept_entry = lib.one("Department").unwrap();
        let dept_prov = StandardProvenance::new(&dept_entry.element, false, &lib).unwrap();
        assert_eq!(dept_prov.ancestors(), &["ESKD".to_string(), "Company".to_string()]);
        assert_eq!(dept_prov.origin(&["strokes_mm", "thin"], &json!(dept.strokes_mm.thin)), ValueOrigin::Inherited("ESKD".into()));
        assert_eq!(dept_prov.origin(&["strokes_mm", "thick"], &json!(dept.strokes_mm.thick)), ValueOrigin::Inherited("Company".into()));
        assert_eq!(dept_prov.origin(&["dimensions", "bold"], &json!(dept.dimensions.bold)), ValueOrigin::Overridden);

        let company_dir = dept_path.parent().unwrap().parent().unwrap().join("Company");
        std::fs::remove_dir_all(company_dir).unwrap();
        let offline_lib = library::load("drawing", project);
        let offline_dept = offline_lib.one("Department").unwrap();
        let offline_prov = StandardProvenance::new(&offline_dept.element, false, &offline_lib).unwrap();
        assert_eq!(offline_prov.origin(&["strokes_mm", "thick"], &json!(dept.strokes_mm.thick)), ValueOrigin::Inherited("Company".into()));
        assert_eq!(offline_prov.origin(&["strokes_mm", "thin"], &json!(dept.strokes_mm.thin)), ValueOrigin::Inherited("ESKD".into()));
        assert_eq!(offline_prov.origin(&["dimensions", "bold"], &json!(dept.dimensions.bold)), ValueOrigin::Overridden);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn layer_properties_and_assignments_inherit_partially_across_levels() {
        let root = std::env::temp_dir().join(format!("datum-layer-inheritance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let project = Some(root.as_path());
        let eskd = load_standard("ESKD", None).unwrap();

        let mut company = eskd.clone();
        company.name = "Company".into();
        company.layers.get_mut("Размеры").unwrap().color = "#0000ff".into();
        company.layers.insert(
            "Размерный текст".into(),
            mcadr_drawing::sheet::LayerStyle { color: "#ff0000".into(), line_type: "solid".into(), width_mm: 0.35 },
        );
        company.layer_assignments.dimension_text = "Размерный текст".into();
        let company_val = edited_standard(&json!(eskd), company.clone()).unwrap();
        assert_eq!(
            company_val["overrides"],
            json!({
                "layers": {
                    "Размеры": { "color": "#0000ff" },
                    "Размерный текст": { "color": "#ff0000", "line_type": "solid", "width_mm": 0.35 }
                },
                "layer_assignments": {
                    "dimension_text": "Размерный текст"
                }
            })
        );
        library::save_drawing_settings(&company_val, None, project).unwrap();

        let mut dept = company.clone();
        dept.name = "Department".into();
        dept.layers.get_mut("Размеры").unwrap().width_mm = 0.25;
        let dept_val = edited_standard(&company_val, dept.clone()).unwrap();
        library::save_drawing_settings(&dept_val, None, project).unwrap();

        let lib = library::load("drawing", project);
        let dept_entry = lib.one("Department").unwrap();
        let prov = StandardProvenance::new(&dept_entry.element, false, &lib).unwrap();
        let dim_layer = &dept.layers["Размеры"];
        assert_eq!(prov.origin(&["layers", "Размеры", "color"], &json!(dim_layer.color)), ValueOrigin::Inherited("Company".into()));
        assert_eq!(prov.origin(&["layers", "Размеры", "line_type"], &json!(dim_layer.line_type)), ValueOrigin::Inherited("ESKD".into()));
        assert_eq!(prov.origin(&["layers", "Размеры", "width_mm"], &json!(dim_layer.width_mm)), ValueOrigin::Overridden);
        assert_eq!(
            prov.origin(&["layer_assignments", "dimension_text"], &json!(dept.layer_assignments.dimension_text)),
            ValueOrigin::Inherited("Company".into())
        );

        let mut broken = dept;
        broken.layer_assignments.contour = "MissingLayer".into();
        assert!(edited_standard(&dept_val, broken).is_err());

        std::fs::remove_dir_all(root).unwrap();
    }

    fn two_sheets() -> crate::Session {
        let mut s = crate::Session::default();
        s.execute("add", &json!({"op":"drawing_sheet","name":"first","standard":"ESKD","format":"A4"})).unwrap();
        s.execute("add", &json!({"op":"drawing_sheet","name":"second","standard":"ESKD","format":"A4"})).unwrap();
        s
    }

    #[test]
    fn view_centers_validate_each_orientation_and_allow_legacy_formats() {
        let mut template = load_standard("ESKD", None).unwrap();
        let format = template.formats.get_mut("A4").unwrap();
        format.landscape_centers.as_mut().unwrap().single[1] = 250.;
        assert!(template.validate().is_err());
        let format = template.formats.get_mut("A4").unwrap();
        format.landscape_centers = None;
        format.portrait_centers.as_mut().unwrap().vertical = [90., 80., 100.];
        assert!(template.validate().is_err());
        template.formats.get_mut("A4").unwrap().portrait_centers = None;
        let value = json!(template);
        assert!(value["formats"]["A4"].get("portrait_centers").is_none());
        assert_eq!(resolve_standard(&value).unwrap(), template);
    }

    #[test]
    fn fixed_centers_reset_manual_moves_only_when_format_or_orientation_changes() {
        let mut s = crate::Session::default();
        s.execute("add", &json!({"op":"prism","name":"part","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":10})).unwrap();
        s.execute("add", &json!({"op":"drawing_sheet","name":"drawing","inputs":["part"],"standard":"ESKD","format":"A4"})).unwrap();
        let page = |s: &crate::Session| s.drawing_pages().unwrap().0.remove(0);
        let first = page(&s);
        let origins = |views: &[crate::drawing::DrawingView]| views.iter().map(|v| v.origin).collect::<Vec<_>>();
        assert_eq!(origins(&first.views), [[59., 213.], [59., 109.], [151., 213.]]);
        let centers = first.centers.unwrap();
        let [main, top, side] = &first.views[..] else { panic!("expected three views") };
        assert_eq!(origins(&first.centered_views(&[side.clone(), main.clone()], centers).unwrap()), [[151., 163.], [59., 163.]]);
        assert_eq!(origins(&first.centered_views(&[top.clone(), main.clone()], centers).unwrap()), [[97., 109.], [97., 213.]]);
        let mut moved = first.views.clone();
        moved[0].origin = [45., 180.];
        s.execute("set_drawing_views", &json!({"sheet":"drawing","views":moved})).unwrap();
        let manual = page(&s).views;
        assert_eq!(origins(&manual), [[45., 180.], [45., 109.], [151., 180.]]);
        let path = std::env::temp_dir().join(format!("datum-centers-{}.json", std::process::id()));
        s.execute("save", &json!({"path":path})).unwrap();
        s.execute("open", &json!({"path":path})).unwrap();
        std::fs::remove_file(path).unwrap();
        s.execute("update_sheet_format", &json!({"sheet":"drawing","format":"A4"})).unwrap();
        assert_eq!(page(&s).views, manual);
        s.execute("update_sheet_format", &json!({"sheet":"drawing","format":"A3"})).unwrap();
        let wide = page(&s).views;
        assert_eq!(origins(&wide), [[120., 213.], [120., 109.], [310., 213.]]);
        s.execute("update_sheet_format", &json!({"sheet":"drawing","orientation":"portrait"})).unwrap();
        let mut tall = page(&s).views;
        assert_eq!(origins(&tall), [[84., 303.], [84., 142.], [217., 303.]]);
        tall[1].origin[1] += 7.;
        s.execute("set_drawing_views", &json!({"sheet":"drawing","views":tall})).unwrap();
        assert_eq!(page(&s).views, tall);
        s.execute("undo", &json!({})).unwrap();
        s.execute("undo", &json!({})).unwrap();
        assert_eq!(page(&s).views, wide);
        s.execute("undo", &json!({})).unwrap();
        assert_eq!(page(&s).views, manual);
    }

    #[test]
    fn fixed_centers_place_one_profile_for_a_plate_or_a_swept_sheet() {
        for (file, part) in [("stamp-slot", "plate"), ("sheet_flange", "l"), ("sheet_flange", "flanged"), ("flange_180", "hem")] {
            let mut s = crate::Session::default();
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../tests/models/{file}.json"));
            s.execute("open", &json!({"path":path})).unwrap();
            s.execute("add", &json!({"op":"drawing_sheet","name":"drawing","inputs":[part],"standard":"ESKD","format":"A4"})).unwrap();
            let page = s.drawing_pages().unwrap().0.remove(0);
            let [view] = &page.views[..] else { panic!("expected one profile") };
            let size = page.projection(view.direction).unwrap().view_size(view);
            assert_eq!([view.origin[0] + size[0] / 2., view.origin[1] + size[1] / 2.], page.centers.unwrap().single);
        }
    }

    #[test]
    fn bends_on_distinct_axes_keep_the_three_views() {
        let mut s = crate::Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_side_flange.json");
        s.execute("open", &json!({"path":path})).unwrap();
        s.execute("add", &json!({"op":"drawing_sheet","name":"drawing","inputs":["side_flanged"],"standard":"ESKD","format":"A4"})).unwrap();
        assert_eq!(s.drawing_pages().unwrap().0[0].views.len(), 3);
    }

    #[test]
    fn sheet_format_and_orientation_move_the_next_sheet_of_the_chain() {
        let mut s = two_sheets();
        let (pages, _) = s.drawing_pages().unwrap();
        assert_eq!(pages[0].sheet.size_mm, [210., 297.]);
        assert_eq!(pages[1].sheet.origin_x_mm, 210.);

        s.execute("update_sheet_format", &json!({"sheet":"first","format":"A3"})).unwrap();
        let (pages, _) = s.drawing_pages().unwrap();
        assert_eq!(pages[0].sheet.size_mm, [420., 297.], "A3 comes landscape");
        assert_eq!(pages[1].sheet.origin_x_mm, 420.);

        s.execute("update_sheet_format", &json!({"sheet":"first","orientation":"portrait"})).unwrap();
        let (pages, _) = s.drawing_pages().unwrap();
        assert_eq!(pages[0].sheet.size_mm, [297., 420.]);
        assert_eq!(pages[1].sheet.origin_x_mm, 297.);

        s.execute("undo", &json!({})).unwrap();
        let (pages, _) = s.drawing_pages().unwrap();
        assert_eq!(pages[0].sheet.size_mm, [420., 297.], "one command, one undo step");
        assert_eq!(pages[1].sheet.origin_x_mm, 420.);
    }

    #[test]
    fn unknown_format_leaves_the_sheet_as_it_was() {
        let mut s = two_sheets();
        for format in ["B5", "A4x3"] {
            let error = s.execute("update_sheet_format", &json!({"sheet":"first","format":format})).unwrap_err();
            assert!(error.contains("is not a format of standard `ESKD`"), "{error}");
        }
        assert!(s.execute("update_sheet_format", &json!({"sheet":"first","orientation":"sideways"})).is_err());
        let (pages, _) = s.drawing_pages().unwrap();
        assert_eq!(pages[0].sheet.format, "A4");
        assert_eq!(pages[0].sheet.size_mm, [210., 297.]);
        assert_eq!(pages[1].sheet.origin_x_mm, 210.);
    }

    #[test]
    fn format_command_refuses_a_feature_that_is_not_a_sheet() {
        let mut s = two_sheets();
        s.execute("add", &json!({"name":"part","op":"prism","polygon":[[0,0],[10,0],[10,10],[0,10]],"z0":0,"z1":5})).unwrap();
        let error = s.execute("update_sheet_format", &json!({"sheet":"part","format":"A3"})).unwrap_err();
        assert!(error.contains("is not a drawing sheet"), "{error}");
    }
}
