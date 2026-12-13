//! A derived standard carries its accepted parent, independent of library changes.
use datum_drawing::sheet::StandardTemplate;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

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

pub(crate) fn changes(before: &Value, after: &Value) -> Vec<String> {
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
    let mut fields = changes(&previous["template"], &next["template"]);
    if fields.is_empty() {
        fields = changes(&previous["ancestors"], &next["ancestors"]);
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
    let changes = difference(&parent["template"], &value).unwrap_or_else(|| json!({}));
    let result = json!({"name":edited.name,"parent":parent,"overrides":changes});
    if resolve_standard(&result)? != edited {
        return Err("cannot remove inherited standard fields".into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{drawing::load_standard, library};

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
}
