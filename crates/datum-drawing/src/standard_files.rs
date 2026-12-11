//! Composition of a drawing standard from a manifest and its component files.

use serde_json::{Map, Value};

pub const MANIFEST: &str = "standard.json";

/// Expands file references into the same JSON shape as a standalone standard.
pub fn assemble(manifest: &str, mut read: impl FnMut(&str) -> Result<String, String>) -> Result<Value, String> {
    let mut standard: Map<String, Value> = serde_json::from_str(manifest).map_err(|e| e.to_string())?;
    let mut component = |reference: &Value| {
        let name = reference.as_str().ok_or("expected a component filename")?;
        if name.starts_with('.') || !name.ends_with(".json") || name.contains(['/', '\\', ':']) || name == MANIFEST {
            return Err(format!("invalid component filename `{name}`"));
        }
        let text = read(name)?;
        serde_json::from_str::<Value>(&text).map_err(|e| format!("{name}: {e}"))
    };
    let frame = component(&standard.remove("frame").ok_or("missing frame reference")?)?;
    standard.insert("margins_mm".into(), frame);
    if let Some(reference) = standard.remove("dimensions") {
        standard.insert("dimensions".into(), component(&reference)?);
    }
    let forms = standard.get_mut("title_blocks").and_then(Value::as_object_mut).ok_or("missing title_blocks references")?;
    for reference in forms.values_mut() {
        *reference = component(reference)?;
    }
    if let Some(value) = standard.get_mut("side_stamps") {
        let stamps = value.as_array_mut().ok_or("side_stamps must be an array of references")?;
        for reference in stamps {
            *reference = component(reference)?;
        }
    }
    Ok(Value::Object(standard))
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
