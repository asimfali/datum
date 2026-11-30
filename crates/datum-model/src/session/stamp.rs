//! Placing a self-contained stamp definition on the final body of a sheet metal part.

use datum_math::Vec2;
use serde::Deserialize;

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Insertion {
    name: String,
    body: String,
    face: String,
    part: Value,
    preset: Option<String>,
    #[serde(default)]
    values: Map<String, Value>,
    at: Option<Vec2>,
    sketch: Option<String>,
    point: Option<String>,
    #[serde(default)]
    quarter_turn: u8,
    #[serde(default)]
    mirrored: bool,
}

pub(super) fn params() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "body": {"type": "string"},
            "face": {"type": "string"},
            "part": {"type": "object"},
            "preset": {"type": "string"},
            "values": {"type": "object", "additionalProperties": {"type": ["number", "string"]}},
            "at": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2},
            "sketch": {"type": "string"},
            "point": {"type": "string"},
            "quarter_turn": {"type": "integer", "minimum": 0, "maximum": 3},
            "mirrored": {"type": "boolean"}
        },
        "required": ["name", "body", "face", "part"],
        "oneOf": [{"required": ["at"]}, {"required": ["sketch", "point"]}],
        "additionalProperties": false
    })
}

impl Session {
    pub(super) fn insert_stamp(&mut self, params: &Map<String, Value>) -> Result<Value, String> {
        let Insertion { name, body, face, part, preset, values, at, sketch, point, quarter_turn, mirrored } =
            serde_json::from_value(Value::Object(params.clone())).map_err(|e| e.to_string())?;
        if name.trim().is_empty() {
            return Err("`name` must not be empty".into());
        }
        if quarter_turn > 3 {
            return Err("`quarter_turn` must be between 0 and 3".into());
        }
        let part = library::stamp_definition(&part, preset.as_deref(), &values)?;
        if part.forming.is_none() {
            return Err("placement needs a stamp defined by a section and a boundary".into());
        }

        let body_ix = self.find(&body)?;
        if !crate::levels::bodies(&self.graph).iter().any(|(_, end)| *end == body) {
            return Err(format!("`{body}` is not the final body of a sheet metal part"));
        }
        let (thickness, radius) = match crate::levels::stamp_sheet_source(&self.graph, body_ix) {
            Some(Op::Sheet { thickness, radius, .. } | Op::Loft { thickness, radius, .. }) => (thickness.clone(), radius.clone()),
            Some(Op::Plate { thickness, .. } | Op::Rolled { thickness, .. }) => (thickness.clone(), None),
            _ => return Err(format!("`{body}` is not sheet metal")),
        };
        let parameters = parameter_values(self.graph.parameters());
        let lookup = |name: &str| parameters.get(name).cloned().unwrap_or_else(|| Err(ExprError::Unknown(name.into())));
        let k_factor = Some(Num::Value(self.flat_k(body_ix, &body, &lookup)?));
        let surface = self.body(&body)?;
        let canonical_face = TopoId::parse(&face).ok_or("`face` must be a topology ID")?;
        let face = format!("{canonical_face:?}");
        datum_ops::face_plane(surface, &face).map_err(|e| e.to_string())?;

        let mut placement = json!({"placement": "point", "input": 1, "quarter_turn": quarter_turn, "mirrored": mirrored});
        let placement_sketch = match (at, sketch, point) {
            (Some(at), None, None) if at.x.is_finite() && at.y.is_finite() => {
                let base = format!("{name}_placement");
                let taken = |key: &str| {
                    key == name || self.graph.find(key).is_some() || self.graph.nodes().iter().any(|node| node.title.as_deref() == Some(key))
                };
                let sketch = if taken(&base) {
                    (2..).map(|i| format!("{base}_{i}")).find(|key| !taken(key)).ok_or("no free name for the placement sketch")?
                } else {
                    base
                };
                let fields = json!({"name": sketch, "op": "sketch", "inputs": [body], "face": face, "sketch": {}});
                add_feature(&mut self.graph, object(fields)?)?;
                placement["at"] = json!(at);
                sketch
            }
            (None, Some(sketch), Some(point)) => {
                let placed = self.value(&sketch)?.sketch().ok_or_else(|| format!("`{sketch}` is not a sketch"))?;
                if placed.face != Some(canonical_face) || placed.developed.is_some() {
                    return Err(format!("sketch `{sketch}` is not on the selected face"));
                }
                if !placed.solved.points.contains_key(&point) {
                    return Err(format!("sketch `{sketch}` has no point `{point}`"));
                }
                placement["point"] = Value::String(point);
                sketch
            }
            _ => return Err("select coordinates `at`, or give both `sketch` and `point`".into()),
        };
        let mut fields = object(json!({
            "name": name, "op": "component", "inputs": [body, placement_sketch], "part": part, "placements": [placement]
        }))?;
        for (key, value) in [("thickness", thickness), ("radius", radius), ("k_factor", k_factor)] {
            if let Some(value) = value {
                fields.insert(key.into(), json!(value));
            }
        }
        add_feature(&mut self.graph, fields)?;
        let mut reply = self.rebuild();
        self.value(&name)?;
        reply["name"] = json!(name);
        Ok(reply)
    }
}

fn object(value: Value) -> Result<Map<String, Value>, String> {
    match value {
        Value::Object(fields) => Ok(fields),
        _ => Err("a feature must be an object".into()),
    }
}
