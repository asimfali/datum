//! Composition of a drawing standard from a manifest and its component files.

use serde_json::Value;

pub const MANIFEST: &str = "standard.json";

pub const PARENT_MANIFEST: &str = "parent/standard.json";

/// Expands a standalone manifest or just the local components of a derived one.
/// The parent bundle is read separately at a fixed location.
pub fn assemble(manifest: &str, mut read: impl FnMut(&str) -> Result<String, String>) -> Result<Value, String> {
    let mut standard: Value = serde_json::from_str(manifest).map_err(|e| e.to_string())?;
    let derived = standard.get("parent").is_some();
    let sections = if derived {
        if standard["parent"]["template"] != PARENT_MANIFEST {
            return Err("invalid parent manifest".into());
        }
        &mut standard["overrides"]
    } else {
        &mut standard
    };
    let fields = sections.as_object_mut().ok_or("expected standard sections")?;
    let mut component = |reference: &mut Value| -> Result<(), String> {
        let name = reference.as_str().ok_or("expected a component filename")?;
        if name.starts_with('.') || !name.ends_with(".json") || name.contains(['/', '\\', ':']) || name == MANIFEST {
            return Err(format!("invalid component filename `{name}`"));
        }
        let text = read(name)?;
        *reference = serde_json::from_str(&text).map_err(|e| format!("{name}: {e}"))?;
        Ok(())
    };
    if let Some(mut frame) = fields.remove("frame") {
        component(&mut frame)?;
        fields.insert("margins_mm".into(), frame);
    } else if !derived {
        return Err("missing frame reference".into());
    }
    if let Some(reference) = fields.get_mut("dimensions") {
        component(reference)?;
    }
    for key in ["title_blocks", "tables"] {
        if let Some(forms) = fields.get_mut(key) {
            for reference in forms.as_object_mut().ok_or_else(|| format!("invalid {key} references"))?.values_mut() {
                component(reference)?;
            }
        }
    }
    if let Some(value) = fields.get_mut("side_stamps") {
        for reference in value.as_array_mut().ok_or("side_stamps must be an array of references")? {
            component(reference)?;
        }
    }
    Ok(standard)
}

pub fn built_in_eskd() -> Result<Value, String> {
    macro_rules! components {
        ($($file:literal),+ $(,)?) => {
            assemble(include_str!("../../../library/drawing/ESKD/standard.json"), |name| match name {
                $($file => Ok(include_str!(concat!("../../../library/drawing/ESKD/", $file)).into()),)+
                _ => Err(format!("unknown ESKD component `{name}`")),
            })
        }
    }
    components!("frame.json", "dimensions.json", "form1.json", "form2.json", "form2a.json", "filing_margin.json", "top_designation.json")
}
