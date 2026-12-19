//! Standalone drawing files (D398). Resolve the source only for calculation.
//! The combined graph is transient and must never be saved as the part.
use std::path::{Component, Path, PathBuf};

use mcadr_drawing::sheet::{Orientation, StandardTemplate};
use mcadr_graph::{Evaluation, Evaluator, Graph};
use mcadr_ops::{DrawingOrientation, Op};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use super::{
    DimensionView, DrawingView, FRAGMENTS_KEY, ProjectionDirection, SKETCH_VIEWS_KEY, STANDARD_KEY, SectionView, VIEWS_KEY, ViewReference,
    expected_section_side, load_standard, next_free_section_letter, resolve_standard, resolve_view_links, valid_section_letter,
};
use crate::session::UNDO_DEPTH;
use crate::{add_feature, build_graph, patch_sketch};
use mcadr_math::expr::parameter_values;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct DrawingFile {
    format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    sketches: BTreeMap<String, mcadr_sketch::Sketch>,
    sheets: Vec<Map<String, Value>>,
}

/// One local sketch instance on a sheet (D453): lower-left sheet position of the sketch origin
/// and the sketch's model millimetres per paper millimetre, as for a projected view.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LocalFragment {
    /// Stable ID of a document-level local sketch.
    pub sketch: String,
    pub origin: [f64; 2],
    pub scale: f64,
}

/// A root view selects an output in a specific model configuration.
/// Face and plane IDs on DrawingView are scoped to this reference.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ViewSource {
    pub document: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    pub output: ViewReference,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub occurrences: Vec<ViewReference>,
}

/// One linked model sketch placed on a sheet (D481): the relative model document, optional
/// execution, the sketch feature ID, the sheet origin and the sketch model millimetres per paper
/// millimetre, matching a local fragment's placement and scale.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SketchView {
    pub document: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    pub sketch: ViewReference,
    pub origin: [f64; 2],
    pub scale: f64,
}

impl SketchView {
    /// Build a linked sketch view with `document` stored relative to the drawing file, as for a
    /// `ViewSource`.
    pub fn new(drawing: &Path, model: &Path, level: Option<String>, sketch: ViewReference, origin: [f64; 2], scale: f64) -> Result<Self, String> {
        let document = relative_path(drawing, model)?;
        check_path(drawing, &document)?;
        let view = Self { document, level, sketch, origin, scale };
        view.validate()?;
        Ok(view)
    }

    fn validate(&self) -> Result<(), String> {
        if self.document.as_os_str().is_empty() || self.document.components().any(|c| matches!(c, Component::Prefix(_) | Component::RootDir)) {
            return Err("expected a relative linked sketch source".into());
        }
        if self.level.as_deref().is_some_and(|level| level.trim().is_empty()) {
            return Err("linked sketch level cannot be empty".into());
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return Err("linked sketch scale must be positive and finite".into());
        }
        if !self.origin.iter().all(|value| value.is_finite()) {
            return Err("linked sketch origin must be finite".into());
        }
        Ok(())
    }
}

/// A sketch choice of a model configuration offered for a linked sketch view (D481).
#[derive(Clone, Debug, PartialEq)]
pub struct SketchChoice {
    pub name: String,
    pub reference: ViewReference,
}

/// Outputs of an explicit transfer of embedded drawing sheets to files on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedDrawing {
    pub model: PathBuf,
    pub drawing: PathBuf,
    pub sheets: usize,
}

/// One work plane in an evaluated source configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewChoicePlane {
    pub name: String,
    pub reference: ViewReference,
    pub direction: ProjectionDirection,
    pub plane: mcadr_ops::SketchPlane,
}

/// Body outputs and work planes of one evaluated source configuration.
pub struct ViewChoices {
    pub outputs: Vec<(String, ViewSource, mcadr_graph::ValueRef)>,
    pub planes: Vec<ViewChoicePlane>,
}

type Sheet = Map<String, Value>;

pub(super) fn prepare_local_sketch(sketch: &mcadr_sketch::Sketch) -> Result<(mcadr_sketch::Sketch, mcadr_ops::Placed), String> {
    let lookup = |name: &str| Err(mcadr_math::expr::ExprError::Unknown(name.to_string()));
    let resolved = sketch.resolve(&lookup)?;
    let source = |_: Option<&str>| Err(mcadr_brep::BrepError::Sketch("a local drawing sketch projects nothing".into()));
    let placed = mcadr_ops::place(&resolved, None, None, None, None, &BTreeMap::new(), &source, None).map_err(|e| e.to_string())?;
    Ok((resolved, placed))
}

fn sheet_items<T: serde::de::DeserializeOwned>(sheet: &Sheet, key: &str) -> Result<Vec<T>, String> {
    match sheet.get("metadata").and_then(|metadata| metadata.get(key)) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => Vec::deserialize(value).map_err(|e| format!("{key}: {e}")),
    }
}

fn set_sheet_items<T: Serialize>(sheet: &mut Sheet, key: &str, items: &[T]) -> Result<(), String> {
    if items.is_empty() && !sheet.get("metadata").is_some_and(|metadata| metadata.get(key).is_some()) {
        return Ok(());
    }
    let metadata = sheet.entry("metadata").or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or("invalid sheet metadata")?;
    if items.is_empty() {
        metadata.remove(key);
    } else {
        metadata.insert(key.into(), serde_json::to_value(items).map_err(|e| e.to_string())?);
    }
    Ok(())
}

fn sheet_fragments(sheet: &Sheet) -> Result<Vec<LocalFragment>, String> {
    sheet_items(sheet, FRAGMENTS_KEY)
}

fn sheet_sketch_views(sheet: &Sheet) -> Result<Vec<SketchView>, String> {
    sheet_items(sheet, SKETCH_VIEWS_KEY)
}

#[derive(Default)]
struct Sources {
    roots: BTreeMap<DimensionView, ViewSource>,
    parents: BTreeMap<DimensionView, DimensionView>,
    keys: Vec<DimensionView>,
}

fn take_sources(sheet: &mut Sheet, path: &Path) -> Result<Sources, String> {
    let Some(data) = sheet.get_mut("metadata").and_then(|m| m.get_mut(VIEWS_KEY)) else { return Ok(Sources::default()) };
    let views = data.as_array_mut().ok_or("expected drawing.views array")?;
    let mut result = Sources::default();
    let mut sources = Vec::new();
    for (i, view) in views.iter_mut().enumerate() {
        let root = view.get("parent").is_none_or(Value::is_null);

        if let Some(value) = view.as_object_mut().and_then(|v| v.remove("source")) {
            if !root {
                return Err(format!("views[{i}]: derived views inherit the parent source"));
            }
            let source: ViewSource = serde_json::from_value(value).map_err(|e| format!("views[{i}]: {e}"))?;
            check_path(path, &source.document)?;
            sources.push((i, source));
        }
    }
    if !sources.is_empty() {
        let mut parsed: Vec<DrawingView> = serde::Deserialize::deserialize(&*data).map_err(|e| e.to_string())?;
        resolve_view_links(&mut parsed)?;
        for (i, source) in sources {
            result.roots.insert(parsed[i].key(), source);
        }
        for view in parsed {
            result.keys.push(view.key());
            if let Some(parent) = view.parent {
                result.parents.insert(view.key(), parent);
            } else if !result.roots.contains_key(&view.key()) {
                return Err("each root view needs a source".into());
            }
        }
    }
    Ok(result)
}

fn check_path(path: &Path, source: &Path) -> Result<(), String> {
    if source.as_os_str().is_empty() || source.components().any(|c| matches!(c, Component::Prefix(_) | Component::RootDir)) {
        return Err("expected a relative drawing source".into());
    }
    if path.with_file_name(source) == path {
        return Err("circular drawing source".into());
    }
    Ok(())
}

/// Editable drawing data. Relative references stay anchored to the opened file.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawingDocument {
    path: PathBuf,
    file: DrawingFile,
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Write `bytes` beside `path` into a freshly created temporary file and rename it over `path`.
/// `create_new` never follows an existing link, and `rename` replaces the directory entry rather
/// than the inode a hard link or symlink points at; an existing foreign temporary file is left
/// untouched.
pub(super) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&temp).map_err(|e| format!("{}: {e}", temp.display()))?;
    let written = file.write_all(bytes);
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(format!("{}: {error}", path.display()));
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(())
}

pub(super) fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    let joined = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(path) };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(component.as_os_str()),
        }
    }
    Ok(out)
}

/// Relative reference from the folder of `drawing` to `model`, with `..` where needed.
fn relative_path(drawing: &Path, model: &Path) -> Result<PathBuf, String> {
    let base = absolute_path(drawing.parent().unwrap_or(Path::new("")))?;
    let target = absolute_path(model)?;
    if base == target {
        return Err("circular drawing source".into());
    }
    let base: Vec<_> = base.components().collect();
    let target: Vec<_> = target.components().collect();
    let common = base.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let mut relative = PathBuf::new();
    for _ in common..base.len() {
        relative.push("..");
    }
    for component in &target[common..] {
        if matches!(component, Component::Prefix(_) | Component::RootDir) {
            return Err("expected a relative drawing source".into());
        }
        relative.push(component.as_os_str());
    }
    Ok(relative)
}

fn sheet_fields(name: &str, standard: &str, format: &str) -> Sheet {
    let mut sheet = Sheet::new();
    sheet.insert("name".into(), Value::String(name.into()));
    sheet.insert("op".into(), Value::String("drawing_sheet".into()));
    sheet.insert("standard".into(), Value::String(standard.into()));
    sheet.insert("format".into(), Value::String(format.into()));
    sheet
}

impl DrawingDocument {
    /// Open without loading the source, even when it is offline.
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = serde_json::from_str(&read(path)?).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::new(path, file)
    }

    /// New standalone drawing with one default sheet; nothing is written until `save`.
    pub fn new_empty(path: &Path) -> Result<Self, String> {
        let file = DrawingFile {
            format: "datum-drawing/1".into(),
            source: None,
            sketches: BTreeMap::new(),
            sheets: vec![sheet_fields("sheet", "ESKD", "A4")],
        };
        Self::new(path, file)
    }

    /// New standalone drawing with a relative model source and one default sheet.
    pub fn new_from_model(path: &Path, model: &Path) -> Result<Self, String> {
        let source = relative_path(path, model).map_err(|e| format!("{}: {e}", path.display()))?;
        let file = DrawingFile {
            format: "datum-drawing/1".into(),
            source: Some(source),
            sketches: BTreeMap::new(),
            sheets: vec![sheet_fields("sheet", "ESKD", "A4")],
        };
        Self::new(path, file)
    }

    fn new(path: &Path, file: DrawingFile) -> Result<Self, String> {
        let doc = Self { path: path.into(), file };
        doc.validate().map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(doc)
    }

    /// A document-wide source on an empty drawing is a default for the first view.
    /// Existing legacy model inputs must not be silently discarded.
    fn append_view(&mut self, index: usize, view: DrawingView, source: Option<&ViewSource>) -> Result<(), String> {
        if view.parent.is_some() == source.is_some() {
            return Err("only a root view requires a source".into());
        }
        let mut entry = serde_json::to_value(view).map_err(|e| e.to_string())?;
        if let Some(source) = source {
            if self.source().is_some() {
                let mut earlier = BTreeSet::new();
                for sheet in self.sheets() {
                    if sheet
                        .get("inputs")
                        .and_then(Value::as_array)
                        .is_some_and(|inputs| inputs.iter().any(|v| !earlier.contains(v.as_str().unwrap_or_default())))
                        || sheet.get("metadata").and_then(|m| m.get(VIEWS_KEY)).and_then(Value::as_array).is_some_and(|v| !v.is_empty())
                    {
                        return Err("existing document-wide model inputs require migration".into());
                    }
                    earlier.insert(sheet["name"].as_str().ok_or("missing sheet name")?);
                }
                self.file.source = None;
            }
            entry["source"] = serde_json::to_value(source).map_err(|e| e.to_string())?;
        }
        let sheet = self.sheets_mut().get_mut(index).ok_or("unknown sheet")?;
        let metadata = sheet.entry("metadata").or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or("invalid sheet metadata")?;
        metadata.entry(VIEWS_KEY).or_insert_with(|| Value::Array(Vec::new())).as_array_mut().ok_or("invalid drawing views")?.push(entry);
        Ok(())
    }

    pub fn next_view_id(&self, index: usize) -> Result<u32, String> {
        let sheet = self.sheets().get(index).ok_or("unknown drawing sheet")?;
        let entries = sheet.get("metadata").and_then(|m| m.get(VIEWS_KEY)).and_then(Value::as_array);
        entries
            .into_iter()
            .flatten()
            .filter_map(|v| v.get("id")?.as_u64())
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| "view IDs exhausted".into())
    }

    /// Build a child from the actual rendered parent, including its source variant and roll.
    pub fn projected_view(
        &self,
        index: usize,
        page: &super::DrawingPage,
        key: DimensionView,
        side: super::ProjectionSide,
    ) -> Result<DrawingView, String> {
        use super::ProjectionSide::*;
        let parent = page.views.iter().find(|v| v.key() == key).ok_or("missing parent view")?;
        let target = page.targets.get(&key).ok_or("missing parent output")?;
        let direction = parent.direction.projected(side)?;
        let projection = page.project_body(target.value.body().ok_or("missing body")?, direction)?;
        let mut view = DrawingView {
            id: Some(self.next_view_id(index)?),
            direction,
            scale: parent.scale,
            parent: Some(key),
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            side: Some(side),
            legacy_key: None,
            origin: parent.origin,
            support: None,
            plane: None,
            detached: false,
        };
        let gap = self.sheet_standard(index)?.view_gap_mm;
        let child = projection.view_size(&view);
        match side {
            Above => view.origin[1] += target.size[1] + gap,
            Below => view.origin[1] -= gap + child[1],
            Right => view.origin[0] += target.size[0] + gap,
            Left => view.origin[0] -= gap + child[0],
        }
        if !projection.fits_placement(page, &view) {
            return Err("projected view does not fit on the sheet or overlaps another view".into());
        }
        Ok(view)
    }

    fn orient_view(&mut self, index: usize, key: DimensionView, direction: ProjectionDirection) -> Result<BTreeSet<DimensionView>, String> {
        direction.frame()?;
        let sheet = self.sheets_mut().get_mut(index).ok_or("unknown drawing sheet")?;
        let entries = sheet.get_mut("metadata").and_then(|m| m.get_mut(VIEWS_KEY)).and_then(Value::as_array_mut).ok_or("missing views")?;
        let mut views = Vec::with_capacity(entries.len());
        for entry in entries.iter_mut() {
            let source = entry.as_object_mut().ok_or("invalid drawing view")?.remove("source");
            let view = serde::Deserialize::deserialize(&*entry).map_err(|e: serde_json::Error| e.to_string())?;
            if let Some(source) = source {
                entry["source"] = source;
            }
            views.push(view);
        }
        // Recover old sides while the original root direction is still available.
        resolve_view_links(&mut views)?;
        let branch = super::deletion::view_branch(&views, key).ok_or("unknown view")?;
        if branch[0].parent.is_some() {
            return Err("change the orientation of the base view".into());
        }
        let keys: BTreeSet<_> = branch.iter().map(|v| v.key()).collect();
        let root = views.iter_mut().find(|v| v.key() == key).ok_or("unknown view")?;
        root.reorient(direction);
        root.support = None;
        root.plane = None;
        resolve_view_links(&mut views)?;
        for (entry, view) in entries.iter_mut().zip(views) {
            if keys.contains(&view.key()) {
                let source = entry.as_object_mut().and_then(|e| e.remove("source"));
                *entry = serde_json::to_value(view).map_err(|e| e.to_string())?;
                if let Some(source) = source {
                    entry["source"] = source;
                }
            }
        }
        Ok(keys)
    }

    /// Replace the cutting-plane supports and viewing side of an existing section contour view.
    pub fn update_section_view(
        &mut self,
        index: usize,
        key: DimensionView,
        direction: ProjectionDirection,
        section: SectionView,
    ) -> Result<(), String> {
        let allowed = self.sheet_standard(index)?.section_mark.allowed_letters();
        let sheet = self.sheets_mut().get_mut(index).ok_or("unknown drawing sheet")?;
        let entries = sheet.get_mut("metadata").and_then(|m| m.get_mut(VIEWS_KEY)).and_then(Value::as_array_mut).ok_or("missing views")?;
        let mut views = Vec::with_capacity(entries.len());
        for entry in entries.iter() {
            let mut value = entry.clone();
            if let Some(object) = value.as_object_mut() {
                object.remove("source");
            }
            views.push(serde::Deserialize::deserialize(&value).map_err(|e: serde_json::Error| e.to_string())?);
        }
        resolve_view_links(&mut views)?;
        let position = views.iter().position(|view| view.key() == key).ok_or("unknown view")?;
        if views[position].section.is_none() {
            return Err("view is not a section contour".into());
        }
        let old_side = views[position].side;
        let old_detached = views[position].detached;
        let old_direction = views[position].direction;
        views[position].direction = direction;
        let mut section = section;
        // The stored letter is the single source of truth; renaming goes through `rename_section`.
        section.letter = views[position].section.as_ref().and_then(|existing| existing.letter.clone());
        if let Some(letter) = section.letter.as_deref()
            && !valid_section_letter(letter, &allowed)
        {
            return Err(format!("invalid section letter `{letter}`"));
        }
        views[position].section = Some(section);
        let direction_changed = old_direction != direction;
        views[position].detached = old_detached;
        if old_side.is_some() {
            if let Some(expected) = expected_section_side(direction) {
                views[position].side = Some(expected);
                if direction_changed && !old_detached {
                    // The view stayed on the paper side of the old direction; changing the view
                    // breaks the projection link, so it becomes freely placed.
                    views[position].detached = true;
                }
            } else if !old_detached {
                // Keep the old side so resolve_view_links rejects the unsupported direction.
                views[position].side = old_side;
            } else {
                views[position].side = old_side;
            }
        }
        resolve_view_links(&mut views)?;
        let source = entries[position].as_object_mut().and_then(|object| object.remove("source"));
        entries[position] = serde_json::to_value(&views[position]).map_err(|e| e.to_string())?;
        if let Some(source) = source {
            entries[position]["source"] = source;
        }
        Ok(())
    }

    /// Explicit view source, following projection links without loading the model.
    /// Legacy drawings use the document-wide source instead.
    pub fn view_source(&self, sheet: usize, view: DimensionView) -> Result<Option<ViewSource>, String> {
        let mut fields = self.sheets().get(sheet).ok_or("unknown sheet")?.clone();
        let mut sources = take_sources(&mut fields, &self.path)?;
        if sources.roots.is_empty() {
            return Ok(None);
        }
        let view = sources.root(view);
        sources.roots.remove(&view).map(Some).ok_or_else(|| format!("unknown view {view:?}"))
    }

    /// Legacy document-wide source.
    pub fn source(&self) -> Option<&Path> {
        self.file.source.as_deref()
    }

    /// Every model file the drawing reads: the document-wide legacy source, each root view's
    /// source or a linked sketch view's model.
    pub fn source_paths(&self) -> Result<Vec<PathBuf>, String> {
        let mut paths = Vec::new();
        if let Some(source) = self.source() {
            paths.push(self.path.with_file_name(source));
        }
        for sheet in &self.file.sheets {
            let mut fields = sheet.clone();
            for source in take_sources(&mut fields, &self.path)?.roots.into_values() {
                paths.push(self.path.with_file_name(source.document));
            }
            for view in sheet_sketch_views(sheet)? {
                paths.push(self.path.with_file_name(view.document));
            }
        }
        Ok(paths)
    }

    pub fn sheets(&self) -> &[Map<String, Value>] {
        &self.file.sheets
    }

    pub fn sheets_mut(&mut self) -> &mut [Map<String, Value>] {
        &mut self.file.sheets
    }

    /// Document-level local sketches by stable ID.
    pub fn local_sketches(&self) -> &BTreeMap<String, mcadr_sketch::Sketch> {
        &self.file.sketches
    }

    /// One local sketch by ID.
    pub fn local_sketch(&self, id: &str) -> Option<&mcadr_sketch::Sketch> {
        self.file.sketches.get(id)
    }

    /// Local sketch instances placed on sheet `index`.
    pub fn local_fragments(&self, index: usize) -> Result<Vec<LocalFragment>, String> {
        let sheet = self.file.sheets.get(index).ok_or_else(|| format!("unknown drawing sheet {index}"))?;
        sheet_fragments(sheet)
    }

    /// Linked model sketch instances placed on sheet `index`.
    pub fn sketch_views(&self, index: usize) -> Result<Vec<SketchView>, String> {
        let sheet = self.file.sheets.get(index).ok_or_else(|| format!("unknown drawing sheet {index}"))?;
        sheet_sketch_views(sheet)
    }

    /// The file this document was opened or will be saved to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The standard template of the sheet, including its accepted snapshot in metadata.
    pub fn sheet_standard(&self, index: usize) -> Result<StandardTemplate, String> {
        let sheet = self.file.sheets.get(index).ok_or_else(|| format!("unknown drawing sheet {index}"))?;
        let standard = sheet.get("standard").and_then(Value::as_str).ok_or("expected sheet standard")?;
        let snapshot = sheet.get("metadata").and_then(|metadata| metadata.get(STANDARD_KEY));
        standard_template(self, standard, snapshot)
    }

    /// Formats of the sheet's accepted standard, longest first.
    pub fn sheet_formats(&self, index: usize) -> Result<Vec<String>, String> {
        Ok(self.sheet_standard(index)?.formats.into_keys().rev().collect())
    }

    /// The explicit sheet orientation or the accepted standard format's default.
    pub fn sheet_orientation(&self, index: usize) -> Result<Orientation, String> {
        let sheet = self.file.sheets.get(index).ok_or_else(|| format!("unknown drawing sheet {index}"))?;
        if let Some(value) = sheet.get("orientation") {
            return serde_json::from_value::<Orientation>(value.clone()).map_err(|e| format!("invalid orientation: {e}"));
        }
        let format = sheet.get("format").and_then(Value::as_str).ok_or("expected sheet format")?;
        let template = self.sheet_standard(index)?;
        Ok(template.formats.get(format).map_or(Orientation::Portrait, |spec| spec.default_orientation))
    }

    fn validate(&self) -> Result<(), String> {
        if self.file.format != "datum-drawing/1" {
            return Err(format!("unsupported drawing format {}", self.file.format));
        }
        if let Some(source) = self.source() {
            check_path(&self.path, source)?;
        }
        if self.sheets().is_empty() {
            return Err("expected at least one drawing sheet".into());
        }
        let mut section_letters = BTreeSet::new();
        for (index, sheet) in self.sheets().iter().enumerate() {
            let Some(views) = sheet.get("metadata").and_then(|metadata| metadata.get(VIEWS_KEY)).and_then(Value::as_array) else { continue };
            let allowed = self.sheet_standard(index)?.section_mark.allowed_letters();
            for (position, view) in views.iter().enumerate() {
                let Some(section) = view.get("section").and_then(Value::as_object) else { continue };
                let Some(letter) = section.get("letter").filter(|value| !value.is_null()) else { continue };
                let Some(letter) = letter.as_str() else {
                    return Err(format!("sheets[{index}]: views[{position}]: section letter must be a string"));
                };
                if !valid_section_letter(letter, &allowed) {
                    return Err(format!("sheets[{index}]: views[{position}]: invalid section letter `{letter}`"));
                }
                if !section_letters.insert(letter.to_owned()) {
                    return Err(format!("sheets[{index}]: duplicate section letter `{letter}`"));
                }
            }
        }
        for (id, sketch) in &self.file.sketches {
            if id.trim().is_empty() {
                return Err("local sketch ID cannot be empty".into());
            }
            prepare_local_sketch(sketch).map_err(|error| format!("local sketch `{id}`: {error}"))?;
        }
        let mut local = Graph::default();
        for (index, sheet) in self.sheets().iter().enumerate() {
            if sheet.get("op").and_then(Value::as_str) != Some("drawing_sheet") {
                return Err(format!("sheets[{index}]: expected drawing_sheet"));
            }
            for (position, fragment) in sheet_fragments(sheet).map_err(|e| format!("sheets[{index}]: {e}"))?.into_iter().enumerate() {
                if !self.file.sketches.contains_key(&fragment.sketch) {
                    return Err(format!("sheets[{index}]: local fragment {position} references unknown sketch `{}`", fragment.sketch));
                }
                if !fragment.scale.is_finite() || fragment.scale <= 0.0 {
                    return Err(format!("sheets[{index}]: local fragment {position} needs a positive finite scale"));
                }
                if !fragment.origin.iter().all(|value| value.is_finite()) {
                    return Err(format!("sheets[{index}]: local fragment {position} needs finite origin coordinates"));
                }
            }
            for (position, view) in sheet_sketch_views(sheet).map_err(|e| format!("sheets[{index}]: {e}"))?.into_iter().enumerate() {
                check_path(&self.path, &view.document)
                    .and_then(|()| view.validate())
                    .map_err(|e| format!("sheets[{index}]: sketch view {position}: {e}"))?;
            }
            let mut fields = sheet.clone();
            let bound = !take_sources(&mut fields, &self.path).map_err(|e| format!("sheets[{index}]: {e}"))?.roots.is_empty();
            if !bound
                && self.source().is_none()
                && fields.get("metadata").and_then(|m| m.get(VIEWS_KEY)).and_then(Value::as_array).is_some_and(|v| !v.is_empty())
            {
                return Err(format!("sheets[{index}]: missing view source"));
            }
            if bound && self.source().is_some() {
                return Err(format!("sheets[{index}]: conflicting document and view sources"));
            }
            if let Some(inputs) = fields.remove("inputs") {
                let names: Vec<String> = serde_json::from_value(inputs).map_err(|e| format!("sheets[{index}]: inputs: {e}"))?;
                match names.as_slice() {
                    [] => (),
                    [name] if local.find(name).is_some() || self.source().is_some() => (),
                    [previous, _] if local.find(previous).is_some() && self.source().is_some() => (),
                    _ => return Err(format!("sheets[{index}]: expected an earlier sheet or a model source")),
                }
            }
            add_feature(&mut local, fields).map_err(|e| format!("sheets[{index}]: {e}"))?;
        }
        Ok(())
    }

    /// Assign a deterministic free letter to every section view missing one (legacy files).
    /// Explicit letters are kept and must already be valid and unique across the document.
    pub fn materialize_section_letters(&mut self) -> Result<(), String> {
        let allowed_per_sheet: Vec<Option<Vec<char>>> = (0..self.file.sheets.len())
            .map(|index| {
                let has_views =
                    self.file.sheets[index].get("metadata").and_then(|metadata| metadata.get(VIEWS_KEY)).and_then(Value::as_array).is_some();
                if !has_views {
                    return Ok(None);
                }
                Ok(Some(self.sheet_standard(index)?.section_mark.allowed_letters()))
            })
            .collect::<Result<_, String>>()?;
        let mut used = BTreeSet::new();
        for (index, sheet) in self.file.sheets.iter().enumerate() {
            let Some(views) = sheet.get("metadata").and_then(|metadata| metadata.get(VIEWS_KEY)).and_then(Value::as_array) else { continue };
            let allowed = allowed_per_sheet[index].as_deref().ok_or("missing views")?;
            for (position, view) in views.iter().enumerate() {
                let Some(section) = view.get("section").and_then(Value::as_object) else { continue };
                let Some(letter) = section.get("letter").filter(|value| !value.is_null()) else { continue };
                let Some(letter) = letter.as_str() else {
                    return Err(format!("sheets[{index}]: views[{position}]: section letter must be a string"));
                };
                if !valid_section_letter(letter, allowed) {
                    return Err(format!("sheets[{index}]: views[{position}]: invalid section letter `{letter}`"));
                }
                if !used.insert(letter.to_owned()) {
                    return Err(format!("sheets[{index}]: duplicate section letter `{letter}`"));
                }
            }
        }
        for (index, sheet) in self.file.sheets.iter_mut().enumerate() {
            let allowed = allowed_per_sheet[index].as_deref();
            let Some(views) = sheet.get_mut("metadata").and_then(|metadata| metadata.get_mut(VIEWS_KEY)).and_then(Value::as_array_mut) else {
                continue;
            };
            let allowed = allowed.ok_or("missing views")?;
            for (position, view) in views.iter_mut().enumerate() {
                let Some(section) = view.as_object_mut().and_then(|object| object.get_mut("section")).and_then(Value::as_object_mut) else {
                    continue;
                };
                match section.get("letter").filter(|value| !value.is_null()) {
                    Some(Value::String(_)) => {}
                    Some(_) => return Err(format!("sheets[{index}]: views[{position}]: section letter must be a string")),
                    None => {
                        let letter = next_free_section_letter(&used, allowed).ok_or("section letters exhausted")?;
                        used.insert(letter.clone());
                        section.insert("letter".into(), Value::String(letter));
                    }
                }
            }
        }
        Ok(())
    }

    /// Explicit section letters used across all sheets of the document.
    pub fn used_section_letters(&self) -> Result<BTreeSet<String>, String> {
        let mut used = BTreeSet::new();
        for (index, sheet) in self.file.sheets.iter().enumerate() {
            let Some(views) = sheet.get("metadata").and_then(|metadata| metadata.get(VIEWS_KEY)).and_then(Value::as_array) else { continue };
            let allowed = self.sheet_standard(index)?.section_mark.allowed_letters();
            for (position, view) in views.iter().enumerate() {
                let Some(section) = view.get("section").and_then(Value::as_object) else { continue };
                let Some(letter) = section.get("letter").filter(|value| !value.is_null()) else { continue };
                let Some(letter) = letter.as_str() else {
                    return Err(format!("sheets[{index}]: views[{position}]: section letter must be a string"));
                };
                if !valid_section_letter(letter, &allowed) {
                    return Err(format!("sheets[{index}]: views[{position}]: invalid section letter `{letter}`"));
                }
                used.insert(letter.to_owned());
            }
        }
        Ok(used)
    }

    /// First free section letter for the sheet's standard, accounting for every explicit letter
    /// across the document.
    pub fn next_section_letter(&self, index: usize) -> Result<String, String> {
        let allowed = self.sheet_standard(index)?.section_mark.allowed_letters();
        next_free_section_letter(&self.used_section_letters()?, &allowed).ok_or_else(|| "section letters exhausted".into())
    }

    /// Rename a section view's designation letter after checking its format and uniqueness across
    /// the whole document. Repeating the same letter for the same view is a no-op.
    pub fn rename_section(&mut self, index: usize, view: DimensionView, letter: &str) -> Result<(), String> {
        let allowed = self.sheet_standard(index)?.section_mark.allowed_letters();
        if !valid_section_letter(letter, &allowed) {
            return Err(format!("invalid section letter `{letter}`"));
        }
        let sheet = self.file.sheets.get(index).ok_or("unknown drawing sheet")?;
        let entries = sheet.get("metadata").and_then(|metadata| metadata.get(VIEWS_KEY)).and_then(Value::as_array).ok_or("missing views")?;
        let mut views = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut value = entry.clone();
            if let Some(object) = value.as_object_mut() {
                object.remove("source");
            }
            views.push(serde::Deserialize::deserialize(&value).map_err(|e: serde_json::Error| e.to_string())?);
        }
        resolve_view_links(&mut views)?;
        let position = views.iter().position(|candidate| candidate.key() == view).ok_or("unknown view")?;
        if views[position].section.is_none() {
            return Err("view is not a section contour".into());
        }
        let existing = views[position].section.as_ref().and_then(|section| section.letter.clone());
        if existing.as_deref() == Some(letter) {
            return Ok(());
        }
        for (sheet_index, other_sheet) in self.file.sheets.iter().enumerate() {
            let Some(other_views) = other_sheet.get("metadata").and_then(|metadata| metadata.get(VIEWS_KEY)).and_then(Value::as_array) else {
                continue;
            };
            for (other_position, other) in other_views.iter().enumerate() {
                if sheet_index == index && other_position == position {
                    continue;
                }
                if other.get("section").and_then(Value::as_object).and_then(|section| section.get("letter")).and_then(Value::as_str) == Some(letter) {
                    return Err(format!("section letter `{letter}` is already used"));
                }
            }
        }
        views[position].section.as_mut().ok_or("view is not a section contour")?.letter = Some(letter.to_owned());
        let target = self.sheets_mut().get_mut(index).ok_or("unknown drawing sheet")?;
        let entries =
            target.get_mut("metadata").and_then(|metadata| metadata.get_mut(VIEWS_KEY)).and_then(Value::as_array_mut).ok_or("missing views")?;
        let source = entries[position].as_object_mut().and_then(|object| object.remove("source"));
        entries[position] = serde_json::to_value(&views[position]).map_err(|e| e.to_string())?;
        if let Some(source) = source {
            entries[position]["source"] = source;
        }
        Ok(())
    }

    /// Validate edits before replacing the drawing. Never serialize the PDF graph.
    pub fn save(&self) -> Result<(), String> {
        let mut materialized = self.clone();
        materialized.materialize_section_letters()?;
        materialized.validate()?;
        let mut bytes = serde_json::to_vec_pretty(&materialized.file).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        write_file_atomic(&self.path, &bytes)
    }

    /// Resolve only models. A drawing cannot be another drawing's source.
    pub fn pdf_graph(&self, level: Option<&str>) -> Result<Graph, String> {
        self.validate()?;
        self.resolve(level, &|_| None)
    }

    fn resolve(&self, level: Option<&str>, lookup: &Lookup<'_>) -> Result<Graph, String> {
        let mut sheets = self.file.sheets.clone();
        let mut selected = self.source().map(|p| (p.to_owned(), level.map(str::to_owned)));
        let mut outputs = BTreeMap::new();
        for (index, sheet) in sheets.iter_mut().enumerate() {
            for (view, source) in take_sources(sheet, &self.path)?.roots {
                source.check_pdf(level).map_err(|e| format!("sheets[{index}] {view:?}: {e}"))?;
                let key = (source.document, source.level);
                if selected.as_ref().is_some_and(|s| s != &key) || outputs.insert(index, source.output).is_some_and(|id| id != source.output) {
                    return Err(format!("sheets[{index}] {view:?}: multiple sources require write_pdf_files"));
                }
                selected = Some(key);
            }
        }
        let graph = if let Some((source, level)) = selected {
            let path = self.path.with_file_name(source);
            model_graph(&path, level.as_deref(), lookup)?
        } else {
            Graph::default()
        };
        attach_sheets(graph, sheets, outputs)
    }
}

/// Explicitly move embedded model drawing sheets to a new pair beside the source: `model` is a
/// copy without `drawing_sheet` features and `drawing` is a standalone drawing whose `source` is
/// the relative path to that copy. The source stays unchanged; existing outputs are never
/// overwritten; a failure leaves neither output behind.
pub fn extract_embedded_drawing(source: &Path, model: &Path, drawing: &Path) -> Result<ExtractedDrawing, String> {
    let source_abs = absolute_path(source)?;
    let model_abs = absolute_path(model)?;
    let drawing_abs = absolute_path(drawing)?;
    if model_abs == source_abs {
        return Err(format!("{}: model output would overwrite the source; choose another path", model.display()));
    }
    if drawing_abs == source_abs {
        return Err(format!("{}: drawing output would overwrite the source; choose another path", drawing.display()));
    }
    if model_abs == drawing_abs {
        return Err(format!("{}: model and drawing outputs are the same file", model.display()));
    }
    if model.exists() {
        return Err(format!("{}: already exists, refusing to overwrite", model.display()));
    }
    if drawing.exists() {
        return Err(format!("{}: already exists, refusing to overwrite", drawing.display()));
    }
    let text = read(source)?;
    let mut tree: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", source.display()))?;
    let format = tree.get("format").and_then(Value::as_str).ok_or_else(|| format!("{}: expected a model file", source.display()))?;
    if format == "datum-drawing/1" {
        return Err(format!("{}: expected a model with embedded sheets, found a standalone drawing", source.display()));
    }
    if format != "datum/1" {
        return Err(format!("{}: unsupported model format `{format}`", source.display()));
    }
    crate::parse_doc(&text).map_err(|e| format!("{}: {e}", source.display()))?;
    let object = tree.as_object_mut().ok_or_else(|| format!("{}: expected a model object", source.display()))?;
    let features =
        object.get_mut("features").and_then(Value::as_array_mut).ok_or_else(|| format!("{}: expected a model features array", source.display()))?;
    let mut sheets = Vec::new();
    let mut sheet_names = BTreeSet::new();
    let mut kept = Vec::with_capacity(features.len());
    for feature in std::mem::take(features) {
        if feature.get("op").and_then(Value::as_str) == Some("drawing_sheet") {
            let sheet = feature.as_object().ok_or_else(|| format!("{}: drawing sheet must be an object", source.display()))?.clone();
            let name =
                sheet.get("name").and_then(Value::as_str).ok_or_else(|| format!("{}: embedded drawing sheet has no name", source.display()))?;
            sheet_names.insert(name.to_owned());
            sheets.push(sheet);
        } else {
            kept.push(feature);
        }
    }
    *features = kept;
    if sheets.is_empty() {
        return Err(format!("{}: no embedded drawing sheets", source.display()));
    }
    if let Some(levels) = object.get("levels").and_then(Value::as_object) {
        for (level_name, level) in levels {
            let changes_sheet = level.get("features").and_then(Value::as_array).is_some_and(|features| {
                features.iter().any(|feature| {
                    feature.get("op").and_then(Value::as_str) == Some("drawing_sheet")
                        || feature.get("name").and_then(Value::as_str).is_some_and(|name| sheet_names.contains(name))
                })
            });
            if changes_sheet {
                return Err(format!(
                    "{}: level `{level_name}` changes an embedded drawing sheet; extracting sheets from levels is unsupported",
                    source.display()
                ));
            }
        }
    }
    let mut model_text = serde_json::to_string_pretty(&tree).map_err(|e| e.to_string())?;
    model_text.push('\n');
    let copy = crate::parse_doc(&model_text).map_err(|e| format!("{}: {e}", model.display()))?;
    let source_path = relative_path(drawing, model)?;
    check_path(drawing, &source_path)?;
    let file = DrawingFile { format: "datum-drawing/1".into(), source: Some(source_path), sketches: BTreeMap::new(), sheets };
    let doc = DrawingDocument::new(drawing, file)?;
    let lookup = |path: &Path| absolute_path(path).ok().filter(|path| path == &model_abs).map(|_| &copy);
    doc.resolve(None, &lookup).map_err(|e| format!("{}: {e}", drawing.display()))?;
    let mut drawing_bytes = serde_json::to_vec_pretty(&doc.file).map_err(|e| e.to_string())?;
    drawing_bytes.push(b'\n');
    write_new_file(model, model_text.as_bytes())?;
    if let Err(error) = write_new_file(drawing, &drawing_bytes) {
        let _ = fs::remove_file(model);
        return Err(error);
    }
    Ok(ExtractedDrawing { model: model.to_path_buf(), drawing: drawing.to_path_buf(), sheets: doc.file.sheets.len() })
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{}: already exists, refusing to overwrite", path.display())
        } else {
            format!("{}: {error}", path.display())
        }
    })?;
    let written = file.write_all(bytes);
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(path);
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(())
}

/// Editable standalone drawing with undo, redo and a saved snapshot.
#[derive(Debug)]
pub struct DrawingSession {
    doc: DrawingDocument,
    saved: DrawingFile,
    undo: Vec<DrawingDocument>,
    redo: Vec<DrawingDocument>,
}

fn standard_template(doc: &DrawingDocument, standard: &str, snapshot: Option<&Value>) -> Result<StandardTemplate, String> {
    match snapshot {
        Some(snapshot) => resolve_standard(snapshot),
        None => load_standard(standard, crate::workspace::project_root(&doc.path).as_deref()),
    }
}

fn next_sheet_name(doc: &DrawingDocument) -> String {
    let taken: BTreeSet<String> = doc
        .file
        .sheets
        .iter()
        .flat_map(|sheet| {
            let name = sheet.get("name").and_then(Value::as_str).map(str::to_owned);
            let title = sheet.get("title").and_then(Value::as_str).map(|title| title.trim().to_owned()).filter(|title| !title.is_empty());
            name.into_iter().chain(title)
        })
        .collect();
    if !taken.contains("sheet") {
        return "sheet".into();
    }
    let mut number = 2_u64;
    loop {
        let candidate = format!("sheet{number}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

impl DrawingSession {
    pub fn open(path: &Path) -> Result<Self, String> {
        Ok(Self::new(DrawingDocument::open(path)?))
    }

    pub fn new_empty(path: &Path) -> Result<Self, String> {
        Ok(Self::new(DrawingDocument::new_empty(path)?))
    }

    pub fn new_from_model(path: &Path, model: &Path) -> Result<Self, String> {
        Ok(Self::new(DrawingDocument::new_from_model(path, model)?))
    }

    /// A scratch session on a copy of `doc`, with its own empty history.
    pub fn from_document(doc: DrawingDocument) -> Result<Self, String> {
        doc.validate()?;
        Ok(Self::new(doc))
    }

    /// A scratch session that starts with a new empty local sketch `id`; dismissing the scratch
    /// session leaves the main drawing completely unchanged.
    pub fn begin_local_sketch(mut doc: DrawingDocument, id: &str) -> Result<Self, String> {
        if id.trim().is_empty() {
            return Err("local sketch ID cannot be empty".into());
        }
        if doc.file.sketches.contains_key(id) {
            return Err(format!("local sketch `{id}` already exists"));
        }
        doc.validate()?;
        doc.file.sketches.insert(id.into(), mcadr_sketch::Sketch::default());
        doc.validate()?;
        Ok(Self::new(doc))
    }

    fn new(doc: DrawingDocument) -> Self {
        let saved = doc.file.clone();
        Self { doc, saved, undo: Vec::new(), redo: Vec::new() }
    }

    pub fn doc(&self) -> &DrawingDocument {
        &self.doc
    }

    pub fn is_modified(&self) -> bool {
        self.doc.file != self.saved
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> Result<(), String> {
        let previous = self.undo.pop().ok_or("nothing to undo")?;
        let current = std::mem::replace(&mut self.doc, previous);
        self.redo.push(current);
        Ok(())
    }

    pub fn redo(&mut self) -> Result<(), String> {
        let next = self.redo.pop().ok_or("nothing to redo")?;
        let current = std::mem::replace(&mut self.doc, next);
        self.undo.push(current);
        Ok(())
    }

    /// Apply a change to a copy; only a changed, validated document becomes a history step.
    /// Legacy sections without a letter are materialized on the first successful edit.
    pub fn edit<R>(&mut self, edit: impl FnOnce(&mut DrawingDocument) -> Result<R, String>) -> Result<R, String> {
        let mut candidate = self.doc.clone();
        candidate.materialize_section_letters()?;
        let result = edit(&mut candidate)?;
        candidate.materialize_section_letters()?;
        candidate.validate()?;
        if candidate.file == self.doc.file {
            return Ok(result);
        }
        let previous = std::mem::replace(&mut self.doc, candidate);
        self.undo.push(previous);
        if self.undo.len() > UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.redo.clear();
        Ok(result)
    }

    pub fn save(&mut self) -> Result<(), String> {
        let mut candidate = self.doc.clone();
        candidate.materialize_section_letters()?;
        candidate.save()?;
        self.doc = candidate;
        self.saved = self.doc.file.clone();
        Ok(())
    }

    pub fn add_view(&mut self, index: usize, view: DrawingView, source: Option<&ViewSource>) -> Result<(), String> {
        self.edit(|doc| doc.append_view(index, view, source))
    }

    /// Render a candidate section edit and verify its layout, support and fit before keeping it.
    fn check_section_view(
        doc: &DrawingDocument,
        index: usize,
        key: DimensionView,
        preview: &mut DrawingPreview,
        lookup: &Lookup<'_>,
    ) -> Result<(), String> {
        let result = preview.render_with(doc, lookup)?;
        let name = doc.sheets().get(index).ok_or("unknown drawing sheet")?["name"].as_str().ok_or("missing sheet name")?.to_owned();
        if let Some(reason) = result.unavailable.get(&(name.clone(), key)) {
            return Err(reason.clone());
        }
        let page = result.pages.iter().find(|page| page.name == name).ok_or("missing drawing page")?;
        let placed = page.views.iter().find(|v| v.key() == key).ok_or("missing placed view")?;
        if let Some(reason) = page.lost_supports.get(&key) {
            return Err(format!("section contours lost support: {reason:?}"));
        }
        if !page.view_fits_placement(placed) {
            return Err("section contours do not fit on the sheet or overlap another view".into());
        }
        Ok(())
    }

    /// Add a section contour view only after its layout and fit checks succeed. A missing letter
    /// is assigned the first free one; an explicit invalid or duplicate letter is an error.
    pub fn add_section_view(&mut self, index: usize, mut view: DrawingView, preview: &mut DrawingPreview, lookup: &Lookup<'_>) -> Result<(), String> {
        self.edit(|doc| {
            let key = view.key();
            let allowed = doc.sheet_standard(index)?.section_mark.allowed_letters();
            let used = doc.used_section_letters()?;
            let section = view.section.as_mut().ok_or("view is not a section contour")?;
            match &section.letter {
                Some(letter) => {
                    if !valid_section_letter(letter, &allowed) {
                        return Err(format!("invalid section letter `{letter}`"));
                    }
                    if used.contains(letter) {
                        return Err(format!("section letter `{letter}` is already used"));
                    }
                }
                None => {
                    section.letter = Some(next_free_section_letter(&used, &allowed).ok_or("section letters exhausted")?);
                }
            }
            doc.append_view(index, view, None)?;
            Self::check_section_view(doc, index, key, preview, lookup)
        })
    }

    pub fn orient_view(
        &mut self,
        index: usize,
        view: DimensionView,
        direction: ProjectionDirection,
        preview: &mut DrawingPreview,
        lookup: &Lookup<'_>,
    ) -> Result<(), String> {
        self.edit(|doc| {
            let branch = doc.orient_view(index, view, direction)?;
            let result = preview.render_with(doc, lookup)?;
            let name = doc.sheets()[index]["name"].as_str().ok_or("missing sheet name")?;
            if let Some(reason) = result.unavailable.get(&(name.to_string(), view)) {
                return Err(reason.clone());
            }
            let page = result.pages.iter().find(|p| p.name == name).ok_or("missing drawing page")?;
            for v in page.views.iter().filter(|v| branch.contains(&v.key())) {
                if let Some(reason) = page.lost_supports.get(&v.key()) {
                    return Err(format!("reoriented view lost its support: {reason:?}"));
                }
                if !page.view_fits_placement(v) {
                    return Err("reoriented view does not fit on the sheet or overlaps another view".into());
                }
            }
            Ok(())
        })
    }

    /// Change a section contour's viewing side or offset only after it lays out and fits.
    pub fn update_section(
        &mut self,
        index: usize,
        view: DimensionView,
        direction: ProjectionDirection,
        section: SectionView,
        preview: &mut DrawingPreview,
        lookup: &Lookup<'_>,
    ) -> Result<(), String> {
        self.edit(|doc| {
            doc.update_section_view(index, view, direction, section)?;
            Self::check_section_view(doc, index, view, preview, lookup)
        })
    }

    /// Rename a section designation letter as one undoable edit after layout/fit verification.
    pub fn rename_section(
        &mut self,
        index: usize,
        view: DimensionView,
        letter: &str,
        preview: &mut DrawingPreview,
        lookup: &Lookup<'_>,
    ) -> Result<(), String> {
        self.edit(|doc| {
            doc.rename_section(index, view, letter)?;
            Self::check_section_view(doc, index, view, preview, lookup)
        })
    }

    pub fn add_sheet(&mut self, standard: &str, format: &str) -> Result<usize, String> {
        self.edit(|doc| {
            let template = standard_template(doc, standard, None)?;
            if !template.formats.contains_key(format) {
                return Err(format!("`{format}` is not a format of standard `{}`", template.name));
            }
            let name = next_sheet_name(doc);
            let index = doc.file.sheets.len();
            doc.file.sheets.push(sheet_fields(&name, standard, format));
            Ok(index)
        })
    }

    pub fn remove_sheet(&mut self, index: usize) -> Result<(), String> {
        self.edit(|doc| {
            if index >= doc.file.sheets.len() {
                return Err(format!("unknown drawing sheet {index}"));
            }
            if doc.file.sheets.len() == 1 {
                return Err("cannot remove the last drawing sheet".into());
            }
            doc.file.sheets.remove(index);
            Ok(())
        })
    }

    pub fn rename_sheet(&mut self, index: usize, name: &str) -> Result<(), String> {
        self.edit(|doc| {
            let old = doc
                .file
                .sheets
                .get(index)
                .ok_or_else(|| format!("unknown drawing sheet {index}"))?
                .get("name")
                .and_then(Value::as_str)
                .ok_or("expected sheet name")?
                .to_owned();
            if name.trim().is_empty() {
                return Err("sheet name cannot be empty".into());
            }
            if old == name {
                return Ok(());
            }
            for (other_index, other) in doc.file.sheets.iter().enumerate() {
                if other_index == index {
                    continue;
                }
                let same_name = other.get("name").and_then(Value::as_str) == Some(name);
                let same_title = other.get("title").and_then(Value::as_str).is_some_and(|title| title.trim() == name);
                if same_name || same_title {
                    return Err(format!("sheet `{name}` already exists"));
                }
            }
            doc.file.sheets[index].insert("name".into(), Value::String(name.into()));
            for sheet in &mut doc.file.sheets {
                let Some(inputs) = sheet.get_mut("inputs").and_then(Value::as_array_mut) else { continue };
                for input in inputs {
                    if input.as_str() == Some(&old) {
                        *input = Value::String(name.into());
                    }
                }
            }
            Ok(())
        })
    }

    pub fn update_sheet_format(&mut self, index: usize, format: &str, orientation: Option<&str>) -> Result<(), String> {
        self.edit(|doc| {
            let template = doc.sheet_standard(index)?;
            let orientation = orientation
                .map(|value| {
                    serde_json::from_value::<DrawingOrientation>(Value::String(value.into())).map_err(|e| format!("invalid orientation: {e}"))
                })
                .transpose()?;
            if !template.formats.contains_key(format) {
                return Err(format!("`{format}` is not a format of standard `{}`", template.name));
            }
            let sheet = doc.file.sheets.get_mut(index).ok_or_else(|| format!("unknown drawing sheet {index}"))?;
            sheet.insert("format".into(), Value::String(format.into()));
            if let Some(orientation) = orientation {
                sheet.insert("orientation".into(), serde_json::to_value(orientation).map_err(|e| e.to_string())?);
            }
            Ok(())
        })
    }

    pub fn update_sheet_standard(&mut self, index: usize, standard: &str) -> Result<(), String> {
        self.edit(|doc| {
            let format = doc
                .file
                .sheets
                .get(index)
                .ok_or_else(|| format!("unknown drawing sheet {index}"))?
                .get("format")
                .and_then(Value::as_str)
                .ok_or("expected sheet format")?
                .to_owned();
            let template = load_standard(standard, crate::workspace::project_root(&doc.path).as_deref())?;
            if !template.formats.contains_key(&format) {
                return Err(format!("`{format}` is not a format of standard `{}`", template.name));
            }
            let sheet = doc.file.sheets.get_mut(index).ok_or_else(|| format!("unknown drawing sheet {index}"))?;
            sheet.insert("standard".into(), Value::String(standard.into()));
            if let Some(metadata) = sheet.get_mut("metadata").and_then(Value::as_object_mut)
                && metadata.contains_key(STANDARD_KEY)
            {
                metadata.insert(STANDARD_KEY.into(), serde_json::to_value(&template).map_err(|e| e.to_string())?);
            }
            Ok(())
        })
    }

    /// Transfer one local sketch by stable ID into this document as one history step, leaving
    /// the rest of the document (path, sheets, other sketches and fragments) untouched.
    pub fn replace_local_sketch(&mut self, id: &str, sketch: mcadr_sketch::Sketch) -> Result<(), String> {
        if id.trim().is_empty() {
            return Err("local sketch ID cannot be empty".into());
        }
        self.edit(|target| {
            target.file.sketches.insert(id.into(), sketch);
            Ok(())
        })
    }

    /// Add a named empty local sketch, or one with the given content.
    pub fn add_local_sketch(&mut self, id: &str, sketch: mcadr_sketch::Sketch) -> Result<(), String> {
        if id.trim().is_empty() {
            return Err("local sketch ID cannot be empty".into());
        }
        self.edit(|doc| {
            if doc.file.sketches.contains_key(id) {
                return Err(format!("local sketch `{id}` already exists"));
            }
            doc.file.sketches.insert(id.into(), sketch);
            Ok(())
        })
    }

    /// Create an empty local sketch with a fresh stable ID.
    pub fn create_local_sketch(&mut self) -> Result<String, String> {
        self.edit(|doc| {
            let id = (1..).map(|k| format!("fragment{k}")).find(|id| !doc.file.sketches.contains_key(id)).ok_or("no free local sketch ID")?;
            doc.file.sketches.insert(id.clone(), mcadr_sketch::Sketch::default());
            Ok(id)
        })
    }

    /// Apply an `edit_sketch` patch to local sketch `id` as one history step.
    pub fn edit_local_sketch(&mut self, id: &str, params: &Map<String, Value>) -> Result<(), String> {
        self.edit(|doc| {
            let sketch = doc.file.sketches.get(id).ok_or_else(|| format!("unknown local sketch `{id}`"))?.clone();
            let mut fields = Map::new();
            fields.insert("sketch".into(), serde_json::to_value(&sketch).map_err(|e| e.to_string())?);
            patch_sketch(&mut fields, params)?;
            let sketch: mcadr_sketch::Sketch =
                serde_json::from_value(fields.remove("sketch").unwrap_or(Value::Null)).map_err(|e| format!("local sketch `{id}`: {e}"))?;
            doc.file.sketches.insert(id.into(), sketch);
            Ok(())
        })
    }

    /// Place a local sketch instance on sheet `sheet` at sheet `origin` and `scale`.
    pub fn place_local_fragment(&mut self, sheet: usize, sketch: &str, origin: [f64; 2], scale: f64) -> Result<usize, String> {
        self.edit(|doc| {
            if !doc.file.sketches.contains_key(sketch) {
                return Err(format!("unknown local sketch `{sketch}`"));
            }
            if !scale.is_finite() || scale <= 0.0 {
                return Err("local fragment scale must be positive and finite".into());
            }
            if !origin.iter().all(|value| value.is_finite()) {
                return Err("local fragment origin must be finite".into());
            }
            let target = doc.file.sheets.get_mut(sheet).ok_or_else(|| format!("unknown drawing sheet {sheet}"))?;
            let mut fragments = sheet_fragments(target)?;
            fragments.push(LocalFragment { sketch: sketch.into(), origin, scale });
            let index = fragments.len() - 1;
            set_sheet_items(target, FRAGMENTS_KEY, &fragments)?;
            Ok(index)
        })
    }

    /// Move or rescale one placed local fragment as one history step.
    pub fn update_local_fragment(&mut self, sheet: usize, index: usize, origin: Option<[f64; 2]>, scale: Option<f64>) -> Result<(), String> {
        self.edit(|doc| {
            let target = doc.file.sheets.get_mut(sheet).ok_or_else(|| format!("unknown drawing sheet {sheet}"))?;
            let mut fragments = sheet_fragments(target)?;
            let fragment = fragments.get_mut(index).ok_or_else(|| format!("unknown local fragment {index}"))?;
            if let Some(origin) = origin {
                if !origin.iter().all(|value| value.is_finite()) {
                    return Err("local fragment origin must be finite".into());
                }
                fragment.origin = origin;
            }
            if let Some(scale) = scale {
                if !scale.is_finite() || scale <= 0.0 {
                    return Err("local fragment scale must be positive and finite".into());
                }
                fragment.scale = scale;
            }
            set_sheet_items(target, FRAGMENTS_KEY, &fragments)
        })
    }

    /// Place a linked model sketch instance on sheet `sheet` as one history step (D481).
    pub fn place_sketch_view(&mut self, sheet: usize, view: SketchView) -> Result<usize, String> {
        view.validate()?;
        self.edit(|doc| {
            let target = doc.file.sheets.get_mut(sheet).ok_or_else(|| format!("unknown drawing sheet {sheet}"))?;
            let mut views = sheet_sketch_views(target)?;
            views.push(view);
            let index = views.len() - 1;
            set_sheet_items(target, SKETCH_VIEWS_KEY, &views)?;
            Ok(index)
        })
    }

    /// Move or rescale one linked sketch view as one history step (D481).
    pub fn update_sketch_view(&mut self, sheet: usize, index: usize, origin: Option<[f64; 2]>, scale: Option<f64>) -> Result<(), String> {
        self.edit(|doc| {
            let target = doc.file.sheets.get_mut(sheet).ok_or_else(|| format!("unknown drawing sheet {sheet}"))?;
            let mut views = sheet_sketch_views(target)?;
            let view = views.get_mut(index).ok_or_else(|| format!("unknown sketch view {index}"))?;
            if let Some(origin) = origin {
                view.origin = origin;
            }
            if let Some(scale) = scale {
                view.scale = scale;
            }
            view.validate()?;
            set_sheet_items(target, SKETCH_VIEWS_KEY, &views)
        })
    }

    /// Remove one linked sketch view as one history step (D481).
    pub fn remove_sketch_view(&mut self, sheet: usize, index: usize) -> Result<(), String> {
        self.edit(|doc| {
            let target = doc.file.sheets.get_mut(sheet).ok_or_else(|| format!("unknown drawing sheet {sheet}"))?;
            let mut views = sheet_sketch_views(target)?;
            if index >= views.len() {
                return Err(format!("unknown sketch view {index}"));
            }
            views.remove(index);
            set_sheet_items(target, SKETCH_VIEWS_KEY, &views)
        })
    }
}

pub(super) type ModelKey = (PathBuf, Option<String>);

pub(super) struct LinkedSketch {
    pub(super) view: SketchView,
    pub(super) data: usize,
}

#[derive(Default)]
pub(super) struct Models {
    pub(super) legacy: Option<ModelKey>,
    loaded: BTreeMap<ModelKey, (Graph, Evaluation)>,
    sheets: BTreeMap<String, Vec<Group>>,
    pub(super) sketches: BTreeMap<String, mcadr_sketch::Sketch>,
    pub(super) linked: BTreeMap<String, Vec<LinkedSketch>>,
    pub(super) prepared: Vec<(mcadr_sketch::Sketch, mcadr_ops::Placed)>,
    sketch_graphs: BTreeMap<ModelKey, Result<Graph, String>>,
    linked_sketches: BTreeMap<(ModelKey, mcadr_brep::TopoId), Result<usize, String>>,
}

struct Group {
    model: ModelKey,
    output: u32,
    views: Value,
}

impl Models {
    pub(super) fn groups(&self, name: &str) -> impl Iterator<Item = (&Graph, &Evaluation, u32, &Value, &ModelKey)> {
        self.sheets.get(name).into_iter().flatten().map(|group| {
            let (graph, evaluation) = &self.loaded[&group.model];
            (graph, evaluation, group.output, &group.views, &group.model)
        })
    }

    /// Resolve one linked sketch by evaluating only its dependency ancestry in the model graph.
    fn resolve_sketch(&mut self, drawing: &Path, view: &SketchView, evaluator: &Evaluator, lookup: &Lookup<'_>) -> Result<usize, String> {
        let model: ModelKey = (drawing.with_file_name(&view.document), view.level.clone());
        let cache_key = (model.clone(), view.sketch.0);
        if let Some(cached) = self.linked_sketches.get(&cache_key) {
            return cached.clone();
        }
        let result = (|| {
            let graph = match self.loaded.get(&model) {
                Some((graph, _)) => graph,
                None => self
                    .sketch_graphs
                    .entry(model.clone())
                    .or_insert_with(|| model_graph(&model.0, model.1.as_deref(), lookup))
                    .as_ref()
                    .map_err(Clone::clone)?,
            };
            let ix = graph
                .nodes()
                .iter()
                .position(|node| node.id == view.sketch.0)
                .ok_or_else(|| format!("{}: missing sketch {:?}", model.0.display(), view.sketch.0))?;
            let node = &graph.nodes()[ix];
            if !matches!(node.op, Op::Sketch { .. }) {
                return Err(format!("{}: `{}` is not a sketch", model.0.display(), node.name));
            }
            let values = parameter_values(graph.parameters());
            let numeric = |name: &str| values.get(name).cloned().unwrap_or_else(|| Err(mcadr_math::expr::ExprError::Unknown(name.into())));
            let resolved = match node.op.resolve(&numeric)? {
                std::borrow::Cow::Borrowed(Op::Sketch { sketch, .. }) => sketch.clone(),
                std::borrow::Cow::Owned(Op::Sketch { sketch, .. }) => sketch,
                _ => return Err(format!("`{}` is not a sketch", node.name)),
            };
            let value = evaluator
                .evaluate_roots(graph, &[ix as mcadr_graph::NodeIx])
                .into_iter()
                .next()
                .ok_or_else(|| format!("{}: sketch `{}` was not evaluated", model.0.display(), node.name))?;
            let value = value.map_err(|error| format!("{}: sketch `{}`: {error}", model.0.display(), node.name))?;
            let placed = value.sketch().ok_or_else(|| format!("{}: `{}` did not evaluate to a sketch", model.0.display(), node.name))?.clone();
            self.prepared.push((resolved, placed));
            Ok(self.prepared.len() - 1)
        })();
        self.linked_sketches.insert(cache_key, result.clone());
        result
    }
}

pub type Lookup<'a> = dyn Fn(&Path) -> Option<&'a crate::levels::Doc> + 'a;

fn model_graph(path: &Path, level: Option<&str>, lookup: &Lookup<'_>) -> Result<Graph, String> {
    if let Some(doc) = lookup(path) {
        return crate::build_doc(path, level, doc);
    }
    let text = read(path)?;
    build_graph(path, level, &text).map_err(|error| {
        if serde_json::from_str::<DrawingFile>(&text).is_ok() {
            format!("{}: drawing-to-drawing references are unsupported", path.display())
        } else {
            error
        }
    })
}

impl ViewSource {
    /// Evaluate one configuration, offering body outputs in reverse construction order and the
    /// work planes in the same pass.
    pub fn choices(drawing: &Path, model: &Path, doc: &crate::levels::Doc, level: Option<&str>) -> Result<ViewChoices, String> {
        let document = relative_path(drawing, model)?;
        check_path(drawing, &document)?;
        let graph = crate::build_doc(model, level, doc)?;
        let evaluation = Evaluator::default().evaluate(&graph);
        let mut outputs = Vec::new();
        let mut planes = Vec::new();
        for (node, result) in graph.nodes().iter().zip(evaluation.results) {
            let Ok(value) = result else { continue };
            if let Some(plane) = value.plane() {
                planes.push(ViewChoicePlane {
                    name: node.name.clone(),
                    reference: ViewReference(node.id),
                    direction: ProjectionDirection::from_plane(plane),
                    plane: *plane,
                });
            }
            if value.body().is_some() {
                let source =
                    Self { document: document.clone(), level: level.map(str::to_owned), output: ViewReference(node.id), occurrences: Vec::new() };
                outputs.push((node.name.clone(), source, value));
            }
        }
        outputs.reverse();
        Ok(ViewChoices { outputs, planes })
    }

    /// Sketch features of one configuration offered for a linked sketch view (D481). Building the
    /// graph does not evaluate bodies.
    pub fn sketch_choices(drawing: &Path, model: &Path, doc: &crate::levels::Doc, level: Option<&str>) -> Result<Vec<SketchChoice>, String> {
        let document = relative_path(drawing, model)?;
        check_path(drawing, &document)?;
        let graph = crate::build_doc(model, level, doc)?;
        let values = parameter_values(graph.parameters());
        let lookup = |name: &str| values.get(name).cloned().unwrap_or_else(|| Err(mcadr_math::expr::ExprError::Unknown(name.into())));
        let mut sketches = Vec::new();
        for node in graph.nodes() {
            if !matches!(node.op, Op::Sketch { .. }) {
                continue;
            }
            if node.enabled.resolve(&lookup).is_ok_and(|value| value == 0.0) {
                continue;
            }
            sketches.push(SketchChoice { name: node.name.clone(), reference: ViewReference(node.id) });
        }
        Ok(sketches)
    }

    fn check_pdf(&self, level: Option<&str>) -> Result<(), String> {
        if !self.occurrences.is_empty() {
            return Err("occurrence paths are unsupported for PDF".into());
        }
        if level.is_some() && level != self.level.as_deref() {
            return Err("level conflicts with view source".into());
        }
        Ok(())
    }
}

impl Sources {
    fn root(&self, mut view: DimensionView) -> DimensionView {
        while let Some(parent) = self.parents.get(&view) {
            view = *parent;
        }
        view
    }
}

/// Reuse this session across edits. Missing models are reported per dependent view.
#[derive(Default)]
pub struct DrawingPreview {
    evaluator: Evaluator,
    cache: super::ProjectionCache,
}

pub struct PreviewResult {
    pub fonts: super::FontStore,
    pub pages: Vec<super::DrawingPage>,
    pub unavailable: BTreeMap<(String, DimensionView), String>,
    /// Unavailable linked sketch views by sheet name and sheet-view index (D481).
    pub unavailable_sketches: BTreeMap<(String, usize), String>,
    pub computed_projections: usize,
    pub reused_projections: usize,
}

#[derive(Default)]
struct Issues {
    views: BTreeMap<(String, DimensionView), String>,
    sketches: BTreeMap<(String, usize), String>,
}

impl DrawingPreview {
    /// Replace a moved model in all explicit views as one edit. Keep the
    /// original references if a configuration, support or annotation is lost.
    pub fn relink(&mut self, doc: &mut DrawingDocument, old: &Path, new: &Path) -> Result<PreviewResult, String> {
        self.relink_with(doc, old, new, &|_| None)
    }

    /// Validate the replacement against the same open models as the preview.
    pub fn relink_with(&mut self, doc: &mut DrawingDocument, old: &Path, new: &Path, lookup: &Lookup<'_>) -> Result<PreviewResult, String> {
        check_path(&doc.path, new)?;
        let mut candidate = doc.clone();
        let mut affected = BTreeSet::new();
        let mut affected_sketches = BTreeSet::new();
        for sheet in candidate.sheets_mut() {
            let mut fields = sheet.clone();
            let sources = take_sources(&mut fields, &doc.path)?;
            let name = fields.get("name").and_then(Value::as_str).ok_or("expected sheet name")?.to_owned();
            if let Some(data) = sheet.get_mut("metadata").and_then(|m| m.get_mut(VIEWS_KEY)).and_then(Value::as_array_mut) {
                for (item, &key) in data.iter_mut().zip(&sources.keys) {
                    if sources.roots[&sources.root(key)].document == old {
                        affected.insert((name.clone(), key));
                        if sources.roots.contains_key(&key) {
                            item["source"]["document"] = serde_json::to_value(new).map_err(|e| e.to_string())?;
                        }
                    }
                }
            }
            if let Some(items) = sheet.get_mut("metadata").and_then(|m| m.get_mut(SKETCH_VIEWS_KEY)).and_then(Value::as_array_mut) {
                for (index, item) in items.iter_mut().enumerate() {
                    if item.get("document").and_then(Value::as_str).is_some_and(|document| Path::new(document) == old) {
                        affected_sketches.insert((name.clone(), index));
                        item["document"] = serde_json::to_value(new).map_err(|e| e.to_string())?;
                    }
                }
            }
        }
        if affected.is_empty() && affected_sketches.is_empty() {
            return Err(format!("no views reference {}", old.display()));
        }
        let result = self.render_with(&candidate, lookup)?;
        for (sheet, key) in &affected {
            if let Some(reason) = result.unavailable.get(&(sheet.clone(), *key)) {
                return Err(reason.clone());
            }
            let page = result.pages.iter().find(|p| p.name == *sheet).ok_or_else(|| format!("cannot verify disabled sheet {sheet}"))?;
            if page.lost_supports.contains_key(key) || page.lost_dimensions().any(|d| d.view() == *key) {
                return Err(format!("{sheet} {key:?}: lost support or dimension"));
            }
        }
        for (sheet, index) in &affected_sketches {
            if let Some(reason) = result.unavailable_sketches.get(&(sheet.clone(), *index)) {
                return Err(reason.clone());
            }
        }
        *doc = candidate;
        Ok(result)
    }

    pub fn render(&mut self, doc: &DrawingDocument) -> Result<PreviewResult, String> {
        self.render_with(doc, &|_| None)
    }

    /// Use an open document for each matching source, falling back to disk.
    pub fn render_with(&mut self, doc: &DrawingDocument, lookup: &Lookup<'_>) -> Result<PreviewResult, String> {
        doc.validate()?;
        let project = crate::workspace::project_root(&doc.path);
        let fonts = super::FontStore::load_dirs(&crate::workspace::font_dirs(project.as_deref())?).map_err(|e| e.to_string())?;
        let mut issues = Issues::default();
        let (graph, models) = doc.clone().prepare_row(None, &self.evaluator, Some(&mut issues), lookup)?;
        let evaluation = self.evaluator.evaluate(&graph);
        self.cache.computed = 0;
        self.cache.reused = 0;
        let pages = super::layout_sources(&graph, &evaluation, project.as_deref(), &BTreeMap::new(), &fonts, &models, &mut self.cache)?;
        Ok(PreviewResult {
            fonts,
            pages,
            unavailable: issues.views,
            unavailable_sketches: issues.sketches,
            computed_projections: self.cache.computed,
            reused_projections: self.cache.reused,
        })
    }
}

impl Models {
    fn resolve_output(&mut self, model: &ModelKey, id: mcadr_brep::TopoId, evaluator: &Evaluator, lookup: &Lookup<'_>) -> Result<u32, String> {
        let (graph, evaluation) = match self.loaded.entry(model.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let graph = self.sketch_graphs.remove(model).unwrap_or_else(|| model_graph(&model.0, model.1.as_deref(), lookup))?;
                let evaluation = evaluator.evaluate(&graph);
                entry.insert((graph, evaluation))
            }
        };
        let output =
            graph.nodes().iter().position(|node| node.id == id).ok_or_else(|| format!("{}: missing view output {id:?}", model.0.display()))?;
        evaluation.results[output]
            .as_ref()
            .map_err(|e| format!("{}: {e}", model.0.display()))?
            .body()
            .ok_or_else(|| format!("{}: expected body {id:?}", model.0.display()))?;
        Ok(output as u32)
    }

    pub(super) fn has_sheet(&self, name: &str) -> bool {
        self.sheets.contains_key(name)
    }
}

impl DrawingDocument {
    fn into_row(self, level: Option<&str>, evaluator: &Evaluator) -> Result<(Graph, Models), String> {
        self.prepare_row(level, evaluator, None, &|_| None)
    }

    fn prepare_row(
        mut self,
        level: Option<&str>,
        evaluator: &Evaluator,
        mut issues: Option<&mut Issues>,
        lookup: &Lookup<'_>,
    ) -> Result<(Graph, Models), String> {
        let mut models = Models { sketches: self.file.sketches.clone(), ..Models::default() };
        let drawing_path = self.path.clone();
        if let Some(path) = self.source() {
            models.legacy = Some((self.path.with_file_name(path), level.map(str::to_owned)));
            let graph = self.resolve(level, lookup)?;
            for (index, sheet) in self.file.sheets.iter().enumerate() {
                let name = sheet["name"].as_str().ok_or("missing sheet name")?.to_owned();
                let linked = resolve_sheet_sketches(&drawing_path, index, &name, sheet, evaluator, &mut models, &mut issues, lookup)?;
                if !linked.is_empty() {
                    models.linked.insert(name, linked);
                }
            }
            return Ok((graph, models));
        }
        for (index, sheet) in self.file.sheets.iter_mut().enumerate() {
            let name = sheet["name"].as_str().ok_or("missing sheet name")?.to_owned();
            let linked = resolve_sheet_sketches(&drawing_path, index, &name, sheet, evaluator, &mut models, &mut issues, lookup)?;
            if !linked.is_empty() {
                models.linked.insert(name.clone(), linked);
            }
            let sources = take_sources(sheet, &drawing_path)?;
            if sources.roots.is_empty() {
                continue;
            }
            let mut groups = BTreeMap::<(ModelKey, u32), Vec<Value>>::new();
            let mut outputs = BTreeMap::new();
            for (root, source) in &sources.roots {
                let key = (drawing_path.with_file_name(&source.document), source.level.clone());
                let resolved = source.check_pdf(level).and_then(|()| models.resolve_output(&key, source.output.0, evaluator, lookup));
                outputs.insert(*root, resolved.map(|ix| (key, ix)));
            }
            let data = sheet.get_mut("metadata").and_then(|m| m.get_mut(VIEWS_KEY)).and_then(Value::as_array_mut).ok_or("missing views")?;
            for (value, &view) in std::mem::take(data).into_iter().zip(&sources.keys) {
                match &outputs[&sources.root(view)] {
                    Ok(key) => groups.entry(key.clone()).or_default().push(value),
                    Err(reason) => {
                        let Some(errors) = issues.as_deref_mut() else { return Err(format!("sheets[{index}] {view:?}: {reason}")) };
                        errors.views.insert((name.clone(), view), reason.clone());
                    }
                }
            }
            models
                .sheets
                .insert(name, groups.into_iter().map(|((model, output), views)| Group { model, output, views: Value::Array(views) }).collect());
        }
        Ok((attach_sheets(Graph::default(), self.file.sheets, BTreeMap::new())?, models))
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_sheet_sketches(
    drawing: &Path,
    index: usize,
    name: &str,
    sheet: &Sheet,
    evaluator: &Evaluator,
    models: &mut Models,
    issues: &mut Option<&mut Issues>,
    lookup: &Lookup<'_>,
) -> Result<Vec<LinkedSketch>, String> {
    let views = sheet_sketch_views(sheet).map_err(|e| format!("sheets[{index}]: {e}"))?;
    let mut out = Vec::with_capacity(views.len());
    for (position, view) in views.into_iter().enumerate() {
        view.validate().map_err(|e| format!("sheets[{index}]: sketch view {position}: {e}"))?;
        match models.resolve_sketch(drawing, &view, evaluator, lookup) {
            Ok(data) => out.push(LinkedSketch { view, data }),
            Err(reason) => {
                let reason = format!("sketch view {position}: {reason}");
                if let Some(issues) = issues.as_deref_mut() {
                    issues.sketches.insert((name.to_owned(), position), reason);
                } else {
                    return Err(format!("sheets[{index}] {reason}"));
                }
            }
        }
    }
    Ok(out)
}

pub(super) fn load_row(path: &Path, level: Option<&str>, evaluator: &Evaluator) -> Result<(Graph, Models), String> {
    match parse_row(path, level)? {
        Row::Model(graph) => Ok((graph, Models::default())),
        Row::Drawing(doc) => doc.into_row(level, evaluator).map_err(|e| format!("{}: {e}", path.display())),
    }
}

enum Row {
    Model(Graph),
    Drawing(DrawingDocument),
}
/// Build one PDF row from an independent drawing or a legacy model with embedded sheets.
pub fn load_pdf_graph(path: &Path, level: Option<&str>) -> Result<Graph, String> {
    match parse_row(path, level)? {
        Row::Model(graph) => Ok(graph),
        Row::Drawing(doc) => doc.resolve(level, &|_| None).map_err(|e| format!("{}: {e}", path.display())),
    }
}

fn parse_row(path: &Path, level: Option<&str>) -> Result<Row, String> {
    let text = read(path)?;
    // Keep the legacy model path single-pass. Only a drawing needs a second
    // parse, and its file contains no source geometry.
    match build_graph(path, level, &text) {
        Ok(graph) => Ok(Row::Model(graph)),
        Err(model_error) => {
            let Ok(drawing) = serde_json::from_str::<DrawingFile>(&text) else {
                return Err(model_error);
            };
            DrawingDocument::new(path, drawing).map(Row::Drawing)
        }
    }
}

// Source selection is by graph output, independent of the producing operation.
fn attach_sheets(mut graph: Graph, sheets: Vec<Sheet>, outputs: BTreeMap<usize, ViewReference>) -> Result<Graph, String> {
    if graph.nodes().iter().any(|node| matches!(node.op, Op::DrawingSheet { .. })) {
        return Err("source contains embedded sheets".into());
    }
    let model_len = graph.nodes().len();
    let local_keys: BTreeSet<_> = sheets
        .iter()
        .flat_map(|sheet| {
            [sheet.get("name").and_then(Value::as_str), sheet.get("title").and_then(Value::as_str).map(str::trim)]
                .into_iter()
                .flatten()
                .map(str::to_owned)
        })
        .collect();
    let mut aliases = BTreeMap::<String, String>::new();
    for (index, mut sheet) in sheets.into_iter().enumerate() {
        let name = sheet["name"].as_str().ok_or("expected sheet name")?.to_owned();
        if let Some(inputs) = sheet.get_mut("inputs").and_then(Value::as_array_mut) {
            let count = inputs.len();
            for (position, input) in inputs.iter_mut().enumerate() {
                let key = input.as_str().ok_or("expected input name")?;
                let model = graph.find(key).is_some_and(|ix| (ix as usize) < model_len);
                if position == 0
                    && let Some(alias) = aliases.get(key)
                {
                    if count == 1 && model {
                        return Err(format!("sheets[{index}]: ambiguous input `{key}`"));
                    }
                    *input = Value::String(alias.clone());
                } else if !model || (position == 0 && count == 2) {
                    return Err(format!("sheets[{index}]: unknown input `{key}`"));
                }
            }
        }
        if let Some(output) = outputs.get(&index) {
            let node = graph.nodes()[..model_len]
                .iter()
                .find(|n| n.id == output.0)
                .ok_or_else(|| format!("sheets[{index}]: missing view output {:?}", output.0))?;
            sheet
                .entry("inputs")
                .or_insert_with(|| Value::Array(vec![]))
                .as_array_mut()
                .ok_or("expected sheet inputs")?
                .push(Value::String(node.name.clone()));
        }
        // Aliases exist only in the combined graph, never in the saved file.
        for field in ["name", "title"] {
            if let Some(Value::String(value)) = sheet.get_mut(field) {
                if field == "title" {
                    *value = value.trim().to_owned();
                }
                let taken = |key: &str| graph.find(key).is_some() || graph.nodes().iter().any(|node| node.title.as_deref() == Some(key));
                if taken(value) {
                    loop {
                        value.insert_str(0, "sheet:");
                        if !local_keys.contains(value) && !taken(value) {
                            break;
                        }
                    }
                }
            }
        }
        let ix = add_feature(&mut graph, sheet).map_err(|e| format!("sheets[{index}]: {e}"))?;
        aliases.insert(name, graph.nodes()[ix as usize].name.clone());
    }
    Ok(graph)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    use serde_json::json;

    #[test]
    fn partial_preview_relinks_and_only_reprojects_changed_inputs() {
        use super::super::{PdfOverrides, write_pdf_files};
        let dir = std::env::temp_dir().join(format!("mcadr-view-relink-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants");
        for file in ["a.json", "b.json", "example.drawing.json"] {
            fs::copy(fixtures.join(file), dir.join(file)).unwrap();
        }
        let path = dir.join("example.drawing.json");
        let mut doc = DrawingDocument::open(&path).unwrap();
        let mut preview = DrawingPreview::default();
        let first = preview.render(&doc).unwrap();
        assert_eq!((first.computed_projections, first.reused_projections), (5, 2));
        let meta = &mut doc.sheets_mut()[1]["metadata"];
        meta[VIEWS_KEY].as_array_mut().unwrap().reverse();
        doc.save().unwrap();
        let mut doc = DrawingDocument::open(&path).unwrap();
        let unchanged = preview.render(&doc).unwrap();
        assert_eq!((unchanged.computed_projections, unchanged.reused_projections), (0, 7));
        let labels = |result: &PreviewResult, values: [&str; 2]| {
            let page = &result.pages[1];
            assert!(page.unresolved_dimensions.is_empty());
            for (i, value) in values.into_iter().enumerate() {
                assert!(page.sheet.texts.iter().any(|t| t.text == value && (t.anchor[0] < 110.) == (i == 0)), "missing {value}");
            }
        };
        labels(&unchanged, ["15", "30"]);
        let model = dir.join("a.json");
        let mut data: Value = serde_json::from_str(&read(&model).unwrap()).unwrap();
        data["levels"]["01"]["parameters"]["height"] = json!(18);
        let open = crate::parse_doc(&data.to_string()).unwrap();
        let live = preview.render_with(&doc, &|path| (path == model).then_some(&open)).unwrap();
        labels(&live, ["18", "30"]);
        assert_eq!((live.computed_projections, live.reused_projections), (2, 5));
        labels(&preview.render(&doc).unwrap(), ["15", "30"]);
        fs::write(&model, data.to_string()).unwrap();
        let changed = preview.render(&doc).unwrap();
        // Saving the same geometry reuses the projections from the open model.
        assert_eq!((changed.computed_projections, changed.reused_projections), (0, 7));
        labels(&changed, ["18", "30"]);
        fs::rename(&model, dir.join("moved.json")).unwrap();
        let offline = preview.render(&doc).unwrap();
        assert_eq!(offline.unavailable.len(), 6);
        assert!(offline.pages[0].views.is_empty());
        assert_eq!(offline.pages[1].views[0].key(), DimensionView::Instance(5));
        assert_eq!(offline.pages[1].lost_dimensions().count(), 2);
        assert!(offline.pages[1].sheet.texts.iter().any(|t| t.text == "25*"));
        let pdf = dir.join("example.pdf");
        let export = || write_pdf_files([path.as_path()], None, None, &pdf, PdfOverrides::default());
        assert!(export().unwrap_err().contains("a.json"));
        let old = Path::new("a.json");
        assert!(preview.relink(&mut doc, old, Path::new("b.json")).is_err());
        assert_eq!(doc.view_source(0, DimensionView::Top).unwrap().unwrap().document, old);
        let restored = preview.relink(&mut doc, old, Path::new("moved.json")).unwrap();
        assert!(restored.unavailable.is_empty());
        labels(&restored, ["18", "30"]);
        doc.save().unwrap();
        assert_eq!(export().unwrap(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn view_move_label_scale_and_undo_reuse_projection_geometry() {
        let dir = temp_dir("incremental-view-layout");
        let model = dir.join("part.json");
        let model_text = json!({
            "format": "datum/1",
            "features": [{"name": "body", "op": "prism", "polygon": [[0, 0], [40, 0], [40, 20], [0, 20]], "z0": 0, "z1": 10}]
        })
        .to_string();
        fs::write(&model, &model_text).unwrap();
        let path = dir.join("drawing.drawing.json");
        let drawing = json!({
            "format": "datum-drawing/1",
            "source": "part.json",
            "sheets": [{
                "name": "sheet", "op": "drawing_sheet", "inputs": ["body"], "standard": "ESKD", "format": "A4",
                "metadata": {(VIEWS_KEY): [
                    {"direction": "front", "origin": [50, 200], "scale": 1},
                    {"direction": "top", "parent": "front", "origin": [50, 130], "scale": 1}
                ]}
            }]
        });
        fs::write(&path, serde_json::to_string_pretty(&drawing).unwrap()).unwrap();
        let doc = DrawingDocument::open(&path).unwrap();
        let mut preview = DrawingPreview::default();
        let first = preview.render(&doc).unwrap();
        assert_eq!((first.computed_projections, first.reused_projections), (3, 0));

        let mut moved = doc.clone();
        {
            let views = moved.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().unwrap();
            views[0]["origin"] = json!([55, 205]);
            views[1]["origin"] = json!([55, 135]);
        }
        let moved_result = preview.render(&moved).unwrap();
        assert_eq!((moved_result.computed_projections, moved_result.reused_projections), (0, 3), "moving a view re-projects");

        let mut labelled = moved.clone();
        labelled.sheets_mut()[0].insert("properties".into(), json!({"title": "Новая надпись"}));
        let labelled_result = preview.render(&labelled).unwrap();
        assert_eq!((labelled_result.computed_projections, labelled_result.reused_projections), (0, 3), "editing a label re-projects");

        let mut scaled = labelled.clone();
        for view in scaled.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().unwrap() {
            view["scale"] = json!(2.0);
        }
        let scaled_result = preview.render(&scaled).unwrap();
        assert_eq!((scaled_result.computed_projections, scaled_result.reused_projections), (0, 3), "changing a view scale re-projects");

        // Changing the source to another body computes only the views that use it; returning to
        // the old source (undo) reuses the geometry retained by the content-keyed cache.
        let mut changed_json: Value = serde_json::from_str(&model_text).unwrap();
        changed_json["features"][0]["z1"] = json!(15);
        let changed_doc = crate::parse_doc(&changed_json.to_string()).unwrap();
        let original_doc = crate::parse_doc(&model_text).unwrap();
        let changed = preview.render_with(&scaled, &|path| (path == model).then_some(&changed_doc)).unwrap();
        assert_eq!((changed.computed_projections, changed.reused_projections), (3, 0));
        let restored = preview.render_with(&scaled, &|path| (path == model).then_some(&original_doc)).unwrap();
        assert_eq!(
            (restored.computed_projections, restored.reused_projections),
            (0, 3),
            "undoing the source change reuses the previous projection geometry"
        );

        let mut session = DrawingSession::open(&path).unwrap();
        session
            .edit(|doc| {
                let views = doc.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().unwrap();
                views[0]["origin"] = json!([60, 210]);
                Ok(())
            })
            .unwrap();
        let edited = preview.render(session.doc()).unwrap();
        assert_eq!((edited.computed_projections, edited.reused_projections), (0, 3));
        session.undo().unwrap();
        let undone = preview.render(session.doc()).unwrap();
        assert_eq!((undone.computed_projections, undone.reused_projections), (0, 3), "drawing undo reuses geometry");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn projection_geometry_reused_between_sheets_and_documents() {
        let dir = temp_dir("projection-reuse-sheets-documents");
        fs::write(
            dir.join("part.json"),
            json!({"format":"datum/1","features":[{"name":"body","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":5}]}).to_string(),
        )
        .unwrap();
        let drawing = json!({
            "format": "datum-drawing/1",
            "source": "part.json",
            "sheets": [
                {"name": "first", "op": "drawing_sheet", "inputs": ["body"], "standard": "ESKD", "format": "A4"},
                {"name": "second", "op": "drawing_sheet", "inputs": ["first", "body"], "standard": "ESKD", "format": "A4"}
            ]
        });
        let first = dir.join("first.drawing.json");
        let second = dir.join("second.drawing.json");
        for path in [&first, &second] {
            fs::write(path, serde_json::to_string_pretty(&drawing).unwrap()).unwrap();
        }
        let mut preview = DrawingPreview::default();
        let doc = DrawingDocument::open(&first).unwrap();
        let reused = preview.render(&doc).unwrap();
        assert_eq!((reused.computed_projections, reused.reused_projections), (3, 3), "the second sheet reuses the first sheet's geometry");
        let other = DrawingDocument::open(&second).unwrap();
        let shared = preview.render(&other).unwrap();
        assert_eq!((shared.computed_projections, shared.reused_projections), (0, 6), "another document reuses the same geometry");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn independent_variants_share_one_sheet_and_reuse_models_across_sheets() {
        use super::super::{FontStore, Geometry, layout_sources};
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let evaluator = Evaluator::default();
        let fonts = FontStore::load_dirs(&crate::workspace::font_dirs(None).unwrap()).unwrap();
        for reverse in [false, true] {
            let mut doc = DrawingDocument::open(&path).unwrap();
            if reverse {
                doc.sheets_mut()[1]["metadata"][VIEWS_KEY].as_array_mut().unwrap().reverse();
            }
            let (graph, models) = doc.into_row(None, &evaluator).unwrap();
            assert_eq!(models.loaded.len(), 3);
            let pages = layout_sources(
                &graph,
                &evaluator.evaluate(&graph),
                None,
                &BTreeMap::new(),
                &fonts,
                &models,
                &mut super::super::ProjectionCache::default(),
            )
            .unwrap();
            assert_eq!(pages.len(), 2);
            assert_eq!(pages[0].views.len(), 2);
            let page = &pages[1];
            assert_eq!(page.dimension_views.len(), 5);
            let span = |id, axis: usize| {
                let (_, range) = page.dimensions.contour_views.iter().find(|(v, _)| *v == DimensionView::Instance(id)).unwrap();
                let mut lo = f64::INFINITY;
                let mut hi = f64::NEG_INFINITY;
                for (stroke, _) in &page.dimensions.contours[range.clone()] {
                    if let Geometry::Line { from, to } = stroke.geometry {
                        lo = lo.min(from[axis]).min(to[axis]);
                        hi = hi.max(from[axis]).max(to[axis]);
                    }
                }
                hi - lo
            };
            assert_eq!([span(1, 1), span(2, 1), span(3, 0), span(4, 0), span(5, 0)], [15., 30., 60., 60., 40.]);
        }
    }

    #[test]
    fn view_source_survives_offline_edits_and_reordering() {
        let dir = std::env::temp_dir().join(format!("mcadr-view-source-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drawing.json");
        let mut model = json!({"format":"datum/1","levels":{"small":{"part":"base","parameters":{"width":12}}},"features":[
            {"name":"base","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":5},
            {"name":"pin","op":"prism","polygon":[[0,0],[4,0],[4,4],[0,4]],"z0":0,"z1":10}
        ]});
        let output = ViewReference(crate::parse(&model.to_string()).unwrap().nodes()[0].id);
        let source = json!({"document":"part.json","level":"small","output":output});
        let drawing = json!({"format":"datum-drawing/1","sheets":[
            {"name":"sheet","op":"drawing_sheet","standard":"ESKD","format":"A4","metadata":{"drawing.views":[
                {"direction":"top","origin":[50.,120.],"scale":1.,"parent":"front"},
                {"direction":"front","origin":[50.,200.],"scale":1.,"source":source}
            ]}}
        ]});
        fs::write(&path, drawing.to_string()).unwrap();
        let mut doc = DrawingDocument::open(&path).unwrap();
        let inherited = doc.view_source(0, DimensionView::Top).unwrap().unwrap();
        assert_eq!(serde_json::to_value(inherited).unwrap(), source);
        doc.save().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&read(&path).unwrap()).unwrap(), drawing);
        model["features"][0]["title"] = json!("Renamed");
        model["features"].as_array_mut().unwrap().reverse();
        let part = dir.join("part.json");
        fs::write(&part, model.to_string()).unwrap();
        let graph = load_pdf_graph(&path, None).unwrap();
        assert_eq!(graph.parameters()["width"], mcadr_math::expr::Num::Value(12.));
        let evaluation = Evaluator::default().evaluate(&graph);
        let (pages, _) = super::super::document_pages(&graph, &evaluation, None).unwrap();
        assert_eq!(pages[0].body_name.as_deref(), Some("base"));
        assert_eq!(pages[0].views.len(), 2);
        assert!(doc.pdf_graph(Some("other")).unwrap_err().contains("conflicts"));
        model["features"][1]["name"] = json!("replacement");
        fs::write(&part, model.to_string()).unwrap();
        assert!(doc.pdf_graph(None).unwrap_err().contains("missing view output"));
        doc.sheets_mut()[0]["metadata"][VIEWS_KEY][0]["source"] = source;
        assert!(doc.save().unwrap_err().contains("inherit"));
        doc.sheets_mut()[0]["metadata"][VIEWS_KEY][0].as_object_mut().unwrap().remove("source");
        doc.sheets_mut()[0]["metadata"][VIEWS_KEY][1]["source"]["occurrences"] = json!([output]);
        doc.save().unwrap();
        assert!(DrawingDocument::open(&path).unwrap().pdf_graph(None).unwrap_err().contains("occurrence"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn offline_round_trip_preserves_names_and_resolves_collisions_only_for_pdf() {
        let dir = std::env::temp_dir().join(format!("datum-offline-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drawing.json");
        let mut expected = json!({"format":"datum-drawing/1","source":"model.json","sheets":[
            {"name":"flange","op":"drawing_sheet","inputs":["flange"],"standard":"ESKD","format":"A4"},
            {"name":"next","op":"drawing_sheet","inputs":["flange","flange"],"standard":"ESKD","format":"A4"}
        ]});
        fs::write(&path, expected.to_string()).unwrap();
        let mut doc = DrawingDocument::open(&path).unwrap();
        assert!(doc.pdf_graph(None).unwrap_err().contains("model.json"));
        doc.sheets_mut()[0].insert("format".into(), json!("A3"));
        doc.save().unwrap();
        expected["sheets"][0]["format"] = json!("A3");
        let mut doc = DrawingDocument::open(&path).unwrap();
        fs::write(dir.join("model.json"), include_str!("../../../../tests/models/flange.json")).unwrap();
        let graph = doc.pdf_graph(None).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let (pages, _) = super::super::document_pages(&graph, &evaluation, None).unwrap();
        assert_eq!(pages.len(), 2);
        assert!(pages.iter().all(|page| page.body_name.as_deref() == Some("flange")));
        doc.save().unwrap();
        doc.sheets_mut()[1].insert("inputs".into(), json!(["flange"]));
        assert!(doc.pdf_graph(None).unwrap_err().contains("ambiguous"));
        doc.sheets_mut()[1].insert("op".into(), json!("prism"));
        assert!(doc.save().is_err());
        assert_eq!(serde_json::from_str::<Value>(&read(&path).unwrap()).unwrap(), expected);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drawing_sources_cannot_form_cycles() {
        let dir = std::env::temp_dir().join(format!("datum-cycle-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, source: &str| {
            let mut file: Value = serde_json::from_str(include_str!("../../../../tests/drawings/standalone.drawing.json")).unwrap();
            file["source"] = json!(source);
            fs::write(dir.join(name), file.to_string()).unwrap();
        };
        let path = dir.join("a.json");
        write("a.json", "a.json");
        assert!(load_pdf_graph(&path, None).unwrap_err().contains("circular"));
        write("a.json", "b.json");
        write("b.json", "a.json");
        assert!(load_pdf_graph(&path, None).unwrap_err().contains("drawing-to-drawing"));
        fs::remove_dir_all(dir).unwrap();
    }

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
        let graph = attach_sheets(graph, sheets, BTreeMap::new()).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let (pages, _) = super::super::document_pages(&graph, &evaluation, None).unwrap();
        assert_eq!(pages.iter().map(|page| page.body_name.as_deref()).collect::<Vec<_>>(), [Some("base"), Some("pin")]);
    }

    #[test]
    fn separate_flange_drawings_preserve_pdf_and_source() {
        let dir = std::env::temp_dir().join(format!("mcadr-drawing-source-{}", std::process::id()));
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

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("datum-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn drawing_session_new_empty_saves_and_opens_round_trip() {
        let dir = temp_dir("drawing-session-empty");
        let path = dir.join("drawing.drawing.json");
        let direct = DrawingDocument::new_empty(&dir.join("direct.json")).unwrap();
        assert_eq!(direct.sheets().len(), 1);
        assert!(!dir.join("direct.json").exists());

        let mut session = DrawingSession::new_empty(&path).unwrap();
        assert!(!path.exists());
        let sheet = &session.doc().sheets()[0];
        assert_eq!(sheet["name"], json!("sheet"));
        assert_eq!(sheet["op"], json!("drawing_sheet"));
        assert_eq!(sheet["standard"], json!("ESKD"));
        assert_eq!(sheet["format"], json!("A4"));
        assert!(session.doc().source().is_none());
        assert!(!session.is_modified());
        assert!(!session.can_undo());
        assert!(!session.can_redo());
        assert!(session.undo().unwrap_err().contains("nothing to undo"));
        assert!(session.redo().unwrap_err().contains("nothing to redo"));

        assert_eq!(session.add_sheet("ESKD", "A3").unwrap(), 1);
        assert_eq!(session.doc().sheets()[1]["name"], json!("sheet2"));
        assert!(session.is_modified());
        assert!(session.can_undo());
        session.save().unwrap();
        assert!(!session.is_modified());
        assert!(session.can_undo());
        let bytes = fs::read(&path).unwrap();
        let file: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(file["format"], json!("datum-drawing/1"));
        assert!(file.get("source").is_none());
        assert!(!String::from_utf8(bytes).unwrap().contains("failed"));

        let reopened = DrawingSession::open(&path).unwrap();
        assert!(!reopened.is_modified());
        assert_eq!(reopened.doc().sheets(), session.doc().sheets());
        session.undo().unwrap();
        assert!(session.is_modified());
        assert!(session.can_redo());
        assert_eq!(session.doc().sheets().len(), 1);
        session.redo().unwrap();
        assert!(!session.is_modified());
        assert_eq!(session.doc().sheets().len(), 2);
        assert!(session.redo().unwrap_err().contains("nothing to redo"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sheet_orientation_and_formats_follow_the_accepted_standard() {
        let dir = temp_dir("drawing-sheet-orientation");
        let path = dir.join("drawing.drawing.json");
        let mut session = DrawingSession::new_empty(&path).unwrap();
        assert_eq!(session.doc().sheet_orientation(0).unwrap(), Orientation::Portrait);
        assert!(session.doc().sheet_formats(0).unwrap().contains(&"A3".to_string()));

        session.update_sheet_format(0, "A3", None).unwrap();
        assert_eq!(session.doc().sheet_orientation(0).unwrap(), Orientation::Landscape);
        session.update_sheet_format(0, "A3", Some("portrait")).unwrap();
        assert_eq!(session.doc().sheet_orientation(0).unwrap(), Orientation::Portrait);

        let mut standard = super::super::load_standard("ESKD", None).unwrap();
        standard.formats.get_mut("A3").unwrap().default_orientation = Orientation::Portrait;
        let snapshot = serde_json::to_value(&standard).unwrap();
        session.update_sheet_format(0, "A4", None).unwrap();
        session
            .edit(|doc| {
                doc.sheets_mut()[0].insert("metadata".into(), json!({STANDARD_KEY: snapshot}));
                doc.sheets_mut()[0].remove("orientation");
                Ok(())
            })
            .unwrap();
        session.update_sheet_format(0, "A3", None).unwrap();
        assert_eq!(session.doc().sheet_orientation(0).unwrap(), Orientation::Portrait, "the accepted snapshot wins");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drawing_session_new_from_model_keeps_a_relative_source_and_the_model_bytes() {
        let dir = temp_dir("drawing-session-model");
        fs::create_dir_all(dir.join("sheets")).unwrap();
        let model = dir.join("part.json");
        let model_bytes = include_str!("../../../../tests/models/flange.json").as_bytes().to_vec();
        fs::write(&model, &model_bytes).unwrap();
        let path = dir.join("sheets/flange.drawing.json");

        let session = DrawingSession::new_from_model(&path, &model).unwrap();
        assert!(!path.exists());
        assert_eq!(session.doc().source(), Some(Path::new("../part.json")));
        assert!(!session.is_modified());
        assert_eq!(session.doc().sheets().len(), 1);
        let other = DrawingSession::new_from_model(&path, &dir.join("other.json")).unwrap();
        assert_eq!(other.doc().source(), Some(Path::new("../other.json")));
        assert!(DrawingDocument::new_from_model(&path, &model).is_ok());
        assert!(DrawingSession::new_from_model(&path, &path).unwrap_err().contains("circular"));
        assert!(DrawingDocument::new_from_model(&path, &dir.join("sheets/./flange.drawing.json")).unwrap_err().contains("circular"));

        let mut session = DrawingSession::new_from_model(&path, &model).unwrap();
        session.add_sheet("ESKD", "A3").unwrap();
        session.rename_sheet(0, "main").unwrap();
        session.update_sheet_format(0, "A3", Some("landscape")).unwrap();
        session.save().unwrap();
        assert_eq!(fs::read(&model).unwrap(), model_bytes);
        let reopened = DrawingSession::open(&path).unwrap();
        assert_eq!(reopened.doc().source(), Some(Path::new("../part.json")));
        assert_eq!(reopened.doc().sheets(), session.doc().sheets());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drawing_session_sheet_operations_validate_and_update_dependencies() {
        let dir = temp_dir("drawing-session-operations");
        let path = dir.join("drawing.drawing.json");
        let mut session = DrawingSession::new_empty(&path).unwrap();
        let initial = session.doc().sheets().to_vec();

        assert!(session.remove_sheet(0).unwrap_err().contains("last"));
        assert!(session.remove_sheet(9).unwrap_err().contains("unknown"));
        assert!(session.rename_sheet(9, "x").unwrap_err().contains("unknown"));
        assert!(session.rename_sheet(0, "").unwrap_err().contains("empty"));
        assert!(session.update_sheet_format(9, "A4", None).unwrap_err().contains("unknown"));
        assert!(session.update_sheet_standard(9, "ESKD").unwrap_err().contains("unknown"));
        assert!(session.update_sheet_format(0, "B5", None).unwrap_err().contains("is not a format of standard `ESKD`"));
        assert!(session.update_sheet_format(0, "A4x3", None).unwrap_err().contains("is not a format of standard `ESKD`"));
        assert!(session.update_sheet_format(0, "A4", Some("sideways")).unwrap_err().contains("invalid orientation"));
        assert!(session.update_sheet_standard(0, "NoSuchStandard").is_err());
        assert!(session.add_sheet("ESKD", "B5").unwrap_err().contains("is not a format of standard `ESKD`"));
        assert!(session.add_sheet("NoSuchStandard", "A4").is_err());
        assert_eq!(session.doc().sheets(), initial.as_slice());
        assert!(!session.can_undo());

        assert_eq!(session.add_sheet("ESKD", "A3").unwrap(), 1);
        assert_eq!(session.add_sheet("ESKD", "A4").unwrap(), 2);
        assert_eq!(session.doc().sheets()[1]["name"], json!("sheet2"));
        assert_eq!(session.doc().sheets()[2]["name"], json!("sheet3"));
        assert!(session.rename_sheet(1, "sheet").unwrap_err().contains("already exists"));
        assert!(session.rename_sheet(1, "sheet3").unwrap_err().contains("already exists"));

        session
            .edit(|doc| {
                doc.sheets_mut()[2].insert("inputs".into(), json!(["sheet"]));
                Ok(())
            })
            .unwrap();
        session.rename_sheet(0, "main").unwrap();
        assert_eq!(session.doc().sheets()[0]["name"], json!("main"));
        assert_eq!(session.doc().sheets()[2]["inputs"], json!(["main"]));

        let before = session.doc().sheets().to_vec();
        assert!(session.remove_sheet(0).unwrap_err().contains("expected an earlier sheet"));
        assert_eq!(session.doc().sheets(), before.as_slice());
        session.remove_sheet(1).unwrap();
        assert_eq!(session.doc().sheets().iter().filter_map(|s| s["name"].as_str()).collect::<Vec<_>>(), ["main", "sheet3"]);

        session.update_sheet_format(0, "A3", Some("portrait")).unwrap();
        let sheet = &session.doc().sheets()[0];
        assert_eq!(sheet["format"], json!("A3"));
        assert_eq!(sheet["orientation"], json!("portrait"));
        session.update_sheet_format(0, "A4", None).unwrap();
        let sheet = &session.doc().sheets()[0];
        assert_eq!(sheet["format"], json!("A4"));
        assert_eq!(sheet["orientation"], json!("portrait"));

        fs::write(dir.join("datum-project.json"), "{}").unwrap();
        let mut shop = load_standard("ESKD", None).unwrap();
        shop.name = "Shop".into();
        crate::library::save_drawing_settings(&json!(shop), None, Some(&dir)).unwrap();
        session.update_sheet_standard(0, "Shop").unwrap();
        assert_eq!(session.doc().sheets()[0]["standard"], json!("Shop"));
        assert!(session.doc().sheets()[0].get("metadata").is_none());
        session.undo().unwrap();
        assert_eq!(session.doc().sheets()[0]["standard"], json!("ESKD"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drawing_session_history_caps_depth_and_skips_failed_or_empty_edits() {
        let dir = temp_dir("drawing-session-history");
        let path = dir.join("drawing.drawing.json");
        let mut session = DrawingSession::new_empty(&path).unwrap();
        session.update_sheet_format(0, "A3", None).unwrap();
        assert!(
            session
                .edit(|doc| {
                    doc.sheets_mut()[0].insert("format".into(), json!("A4"));
                    Err::<(), _>("boom".to_owned())
                })
                .unwrap_err()
                .contains("boom")
        );
        assert_eq!(session.doc().sheets()[0]["format"], json!("A3"));
        assert!(
            session
                .edit(|doc| {
                    doc.sheets_mut()[0].insert("op".into(), json!("prism"));
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(session.doc().sheets()[0]["op"], json!("drawing_sheet"));
        session.edit(|_| Ok(())).unwrap();
        session.undo().unwrap();
        assert_eq!(session.doc().sheets()[0]["format"], json!("A4"));
        assert!(!session.can_undo());
        assert!(session.can_redo());
        session.update_sheet_format(0, "A3", None).unwrap();
        assert!(!session.can_redo());
        assert!(session.can_undo());

        let mut depth = DrawingSession::new_empty(&dir.join("depth.drawing.json")).unwrap();
        for step in 0..crate::session::UNDO_DEPTH + 5 {
            depth.update_sheet_format(0, if step % 2 == 0 { "A3" } else { "A4" }, None).unwrap();
        }
        let mut undone = 0;
        while depth.can_undo() {
            depth.undo().unwrap();
            undone += 1;
        }
        assert_eq!(undone, crate::session::UNDO_DEPTH);
        assert!(depth.undo().unwrap_err().contains("nothing to undo"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn linked_sketch_tracks_removal_and_undo_in_open_model() {
        let dir = temp_dir("linked-sketch-undo");
        let path = dir.join("sheet.mdw");
        let model = dir.join("part.mpt");
        fs::write(
            &model,
            json!({"format":"datum/1","features":[
                {"name":"outline","op":"sketch","sketch":{"points":{"a":[0,0],"b":[28,0]},"lines":{"edge":{"from":"a","to":"b"}}}}
            ]})
            .to_string(),
        )
        .unwrap();
        let mut part = crate::Session::default();
        part.execute("open", &json!({"path":model})).unwrap();
        let choices = ViewSource::sketch_choices(&path, &model, part.document(), None).unwrap();
        let mut drawing = DrawingSession::new_empty(&path).unwrap();
        let view = SketchView::new(&path, &model, None, choices[0].reference, [40., 160.], 1.).unwrap();
        drawing.place_sketch_view(0, view).unwrap();
        let mut preview = DrawingPreview::default();
        let mut render = |part: &crate::Session| preview.render_with(drawing.doc(), &|file| (file == model).then(|| part.document())).unwrap();
        let before = render(&part);
        assert_eq!(before.computed_projections, 0);
        assert_eq!(before.pages[0].strokes.len(), 1);
        part.execute("remove", &json!({"name":"outline"})).unwrap();
        let missing = render(&part);
        assert!(missing.unavailable_sketches[&("sheet".into(), 0)].contains("missing sketch"));
        assert!(missing.pages[0].strokes.is_empty());
        part.execute("undo", &json!({})).unwrap();
        let restored = render(&part);
        assert!(restored.unavailable_sketches.is_empty());
        assert_eq!(restored.pages[0].strokes.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn linked_sketch_views_mix_with_body_and_local_fragment_survive_missing_model_and_export_pdf() {
        use super::super::{PdfOverrides, write_pdf_files};
        use mcadr_drawing::pdf::Geometry;
        let dir = temp_dir("linked-sketch-views");
        let path = dir.join("sheet.drawing.json");
        let model = dir.join("part.json");
        let mut model_json = json!({
            "format": "datum/1",
            "parameters": {"d": 10},
            "features": [
                {
                    "name": "outline",
                    "op": "sketch",
                    "sketch": {
                        "points": {"o": [0, 0]},
                        "circles": {"c": {"center": "o", "diameter": "d"}}
                    }
                },
                {
                    "name": "profile",
                    "op": "sketch",
                    "sketch": {
                        "points": {"a": [0, 0], "b": [30, 0], "c": [30, 20], "d": [0, 20]},
                        "lines": {
                            "ab": {"from": "a", "to": "b"},
                            "bc": {"from": "b", "to": "c"},
                            "cd": {"from": "c", "to": "d"},
                            "da": {"from": "d", "to": "a"}
                        }
                    }
                },
                {"name": "plate", "op": "extrude", "inputs": ["profile"], "z0": 0, "z1": 5},
                {
                    "name": "open",
                    "op": "sketch",
                    "sketch": {
                        "points": {"a": [0, 0], "b": [5, 0]},
                        "lines": {"l": {"from": "a", "to": "b"}}
                    }
                },
                {"name":"broken","op":"extrude","inputs":["open"],"z0":0,"z1":1}
            ]
        });
        let model_text = model_json.to_string();
        fs::write(&model, &model_text).unwrap();

        let parsed = crate::parse_doc(&model_text).unwrap();
        let graph = parsed.graph(None).unwrap();
        let id = |name: &str| ViewReference(graph.nodes().iter().find(|node| node.name == name).unwrap().id);
        let choices = ViewSource::sketch_choices(&path, &model, &parsed, None).unwrap();
        assert_eq!(choices.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["outline", "profile", "open"]);
        assert!(choices.iter().any(|c| c.name == "outline" && c.reference == id("outline")));

        let mut session = DrawingSession::new_empty(&path).unwrap();
        let body_source = ViewSource { document: PathBuf::from("part.json"), level: None, output: id("plate"), occurrences: Vec::new() };
        let body_view = crate::drawing::DrawingView {
            legacy_key: None,
            side: None,
            support: None,
            plane: None,
            parent: None,
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            detached: false,
            id: Some(1),
            direction: ProjectionDirection::Front,
            origin: [10., 200.],
            scale: 1.0,
        };
        session.add_view(0, body_view, Some(&body_source)).unwrap();
        let local = session.create_local_sketch().unwrap();
        session
            .edit_local_sketch(&local, json!({"points": {"a": [0, 0], "b": [12, 0]}, "lines": {"l": {"from": "a", "to": "b"}}}).as_object().unwrap())
            .unwrap();
        session.place_local_fragment(0, &local, [100., 100.], 1.0).unwrap();

        let linked = SketchView::new(&path, &model, None, id("outline"), [50., 120.], 1.0).unwrap();
        assert_eq!(linked.document, Path::new("part.json"));
        session.place_sketch_view(0, linked.clone()).unwrap();
        let mut half = linked.clone();
        half.origin = [150., 120.];
        half.scale = 2.0;
        session.place_sketch_view(0, half).unwrap();
        assert_eq!(session.doc().sketch_views(0).unwrap().len(), 2);

        let mut preview = DrawingPreview::default();
        let radii = |result: &PreviewResult| -> Vec<f64> {
            let mut radii: Vec<f64> = result.pages[0]
                .strokes
                .iter()
                .filter_map(|stroke| match stroke.geometry {
                    Geometry::Arc { radius_mm, .. } => Some(radius_mm),
                    _ => None,
                })
                .collect();
            radii.sort_by(f64::total_cmp);
            radii
        };
        let lines = |result: &PreviewResult| -> Vec<f64> {
            let mut lengths: Vec<f64> = result.pages[0]
                .strokes
                .iter()
                .filter_map(|stroke| match stroke.geometry {
                    Geometry::Line { from, to } => Some(libm::hypot(to[0] - from[0], to[1] - from[1])),
                    _ => None,
                })
                .collect();
            lengths.sort_by(f64::total_cmp);
            lengths
        };
        let result = preview.render(session.doc()).unwrap();
        assert!(result.unavailable.is_empty(), "{:?}", result.unavailable);
        assert!(result.unavailable_sketches.is_empty(), "{:?}", result.unavailable_sketches);
        let page = &result.pages[0];
        assert!(page.targets.contains_key(&DimensionView::Instance(1)));
        assert!(page.dimension_views.contains_key(&DimensionView::Instance(1)));
        assert!(page.lost_supports.is_empty());
        assert_eq!(radii(&result), [2.5, 5.0]);
        assert_eq!(lines(&result), [5., 5., 12., 30., 30.]);

        // Removing the linked sketch from the model is diagnosed while the local fragment stays.
        let mut without_outline = model_json.clone();
        without_outline["features"].as_array_mut().unwrap().retain(|feature| feature["name"] != "outline");
        fs::write(&model, without_outline.to_string()).unwrap();
        let lost = preview.render(session.doc()).unwrap();
        assert_eq!(lost.unavailable_sketches.len(), 2);
        assert!(lost.unavailable_sketches[&("sheet".into(), 0)].contains("missing sketch"));
        assert_eq!(lines(&lost), [5., 5., 12., 30., 30.]);
        fs::write(&model, model_json.to_string()).unwrap();

        // Editing the sketch parameter updates both linked instances; unrelated body edits do not change it.
        model_json["parameters"]["d"] = json!(20);
        fs::write(&model, model_json.to_string()).unwrap();
        let grown = preview.render(session.doc()).unwrap();
        assert_eq!(radii(&grown), [5.0, 10.0]);
        model_json["features"][2]["z1"] = json!(8);
        fs::write(&model, model_json.to_string()).unwrap();
        let body_edit = preview.render(session.doc()).unwrap();
        assert_eq!(radii(&body_edit), [5.0, 10.0]);
        assert_eq!(lines(&body_edit), [8., 8., 12., 30., 30.]);

        // History: placement, update and removal are single steps.
        let before = session.doc().sketch_views(0).unwrap();
        let mut extra = linked.clone();
        extra.origin = [70., 70.];
        session.place_sketch_view(0, extra).unwrap();
        assert_eq!(session.doc().sketch_views(0).unwrap().len(), 3);
        session.undo().unwrap();
        assert_eq!(session.doc().sketch_views(0).unwrap(), before);
        session.redo().unwrap();
        assert_eq!(session.doc().sketch_views(0).unwrap().len(), 3);
        session.undo().unwrap();
        session.update_sketch_view(0, 0, Some([55., 105.]), Some(1.5)).unwrap();
        assert_eq!((session.doc().sketch_views(0).unwrap()[0].origin, session.doc().sketch_views(0).unwrap()[0].scale), ([55., 105.], 1.5));
        session.undo().unwrap();
        assert_eq!(session.doc().sketch_views(0).unwrap(), before);
        assert!(session.place_sketch_view(0, SketchView { document: PathBuf::from("/absolute.json"), ..linked.clone() }).is_err());
        assert!(session.update_sketch_view(0, 0, None, Some(0.0)).is_err());

        // A missing model is reported without losing or blocking local fragments.
        fs::remove_file(&model).unwrap();
        let missing = preview.render(session.doc()).unwrap();
        assert_eq!(missing.unavailable.len(), 1);
        assert_eq!(missing.unavailable_sketches.len(), 2);
        assert!(missing.unavailable_sketches[&("sheet".into(), 0)].contains("part.json"));
        assert_eq!(lines(&missing), [12.0]);
        assert!(radii(&missing).is_empty(), "no linked sketch or body geometry while the model is missing");
        session.edit_local_sketch(&local, json!({"points": {"b": [18, 0]}}).as_object().unwrap()).unwrap();
        let edited = preview.render(session.doc()).unwrap();
        assert_eq!(lines(&edited), [18.0]);
        assert_eq!(edited.unavailable_sketches.len(), 2);
        session.undo().unwrap();
        assert_eq!(lines(&preview.render(session.doc()).unwrap()), [12.0]);
        session.save().unwrap();

        // Relink the missing source on all views, including the linked sketch instances.
        let moved = dir.join("moved.json");
        fs::write(&moved, model_json.to_string()).unwrap();
        let mut relinked = session.doc().clone();
        let result = preview.relink(&mut relinked, Path::new("part.json"), Path::new("moved.json")).unwrap();
        assert!(result.unavailable.is_empty());
        assert!(result.unavailable_sketches.is_empty());
        assert_eq!(relinked.sketch_views(0).unwrap()[0].document, Path::new("moved.json"));
        assert_eq!(relinked.view_source(0, DimensionView::Instance(1)).unwrap().unwrap().document, Path::new("moved.json"));
        assert_eq!(radii(&result), [5.0, 10.0]);
        assert_eq!(lines(&result), [8., 8., 12., 30., 30.]);
        relinked.save().unwrap();

        let pdf = dir.join("mixed.pdf");
        assert_eq!(write_pdf_files([path.as_path()], None, None, &pdf, PdfOverrides::default()).unwrap(), 1);
        let bytes = fs::read(&pdf).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        let saved: Value = serde_json::from_str(&read(&path).unwrap()).unwrap();
        assert_eq!(saved["sheets"][0]["metadata"][SKETCH_VIEWS_KEY].as_array().unwrap().len(), 2);
        assert_eq!(saved["sheets"][0]["metadata"][FRAGMENTS_KEY].as_array().unwrap().len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn linked_sketch_evaluates_its_support_dependencies_without_bodies() {
        use mcadr_drawing::pdf::Geometry;
        let dir = temp_dir("linked-sketch-support");
        let path = dir.join("sheet.drawing.json");
        let model = dir.join("part.json");
        let text = json!({
            "format": "datum/1",
            "parameters": {"offset": 5},
            "features": [
                {"name": "mid", "op": "plane", "base": "xy", "offset": "offset"},
                {
                    "name": "outline",
                    "op": "sketch",
                    "inputs": ["mid"],
                    "sketch": {
                        "points": {"o": [0, 0]},
                        "circles": {"c": {"center": "o", "diameter": 10}}
                    }
                }
            ]
        })
        .to_string();
        fs::write(&model, &text).unwrap();
        let parsed = crate::parse_doc(&text).unwrap();
        let graph = parsed.graph(None).unwrap();
        let id = ViewReference(graph.nodes().iter().find(|node| node.name == "outline").unwrap().id);
        let mut session = DrawingSession::new_empty(&path).unwrap();
        let view = SketchView::new(&path, &model, None, id, [40., 100.], 1.0).unwrap();
        session.place_sketch_view(0, view).unwrap();

        let result = DrawingPreview::default().render(session.doc()).unwrap();
        assert!(result.unavailable.is_empty());
        assert!(result.unavailable_sketches.is_empty(), "{:?}", result.unavailable_sketches);
        let radius = result.pages[0]
            .strokes
            .iter()
            .find_map(|stroke| match stroke.geometry {
                Geometry::Arc { radius_mm, .. } => Some(radius_mm),
                _ => None,
            })
            .unwrap();
        assert_eq!(radius, 5.0);

        // Losing the supporting work plane gives a diagnostic instead of a build.
        let mut broken: Value = serde_json::from_str(&text).unwrap();
        broken["features"].as_array_mut().unwrap().remove(0);
        fs::write(&model, broken.to_string()).unwrap();
        let missing = DrawingPreview::default().render(session.doc()).unwrap();
        assert_eq!(missing.unavailable_sketches.len(), 1);
        fs::write(&model, &text).unwrap();
        assert!(DrawingPreview::default().render(session.doc()).unwrap().unavailable_sketches.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_fragment_instances_track_source_edits_undo_save_and_pdf() {
        use super::super::{PdfOverrides, write_pdf_files};
        let dir = temp_dir("local-fragments");
        let path = dir.join("local.drawing.json");
        let mut session = DrawingSession::new_empty(&path).unwrap();
        let id = session.create_local_sketch().unwrap();
        assert_eq!(id, "fragment1");
        session
            .edit_local_sketch(
                &id,
                json!({
                    "points": {"a": [0, 0], "b": [20, 0], "c": [20, 10], "d": [0, 10]},
                    "lines": {
                        "ab": {"from": "a", "to": "b"},
                        "bc": {"from": "b", "to": "c"},
                        "cd": {"from": "c", "to": "d"},
                        "da": {"from": "d", "to": "a"}
                    }
                })
                .as_object()
                .unwrap(),
            )
            .unwrap();
        session.place_local_fragment(0, &id, [50., 100.], 1.0).unwrap();
        session.place_local_fragment(0, &id, [140., 100.], 2.0).unwrap();
        assert_eq!(
            session.doc().local_fragments(0).unwrap(),
            vec![
                LocalFragment { sketch: id.clone(), origin: [50., 100.], scale: 1.0 },
                LocalFragment { sketch: id.clone(), origin: [140., 100.], scale: 2.0 },
            ]
        );

        let widths = |doc: &DrawingDocument| -> Vec<f64> {
            let preview = DrawingPreview::default().render(doc).unwrap();
            let mut widths: Vec<f64> = preview.pages[0]
                .strokes
                .iter()
                .filter_map(|stroke| match stroke.geometry {
                    mcadr_drawing::pdf::Geometry::Line { from, to } if from[1] == to[1] => Some((to[0] - from[0]).abs()),
                    _ => None,
                })
                .collect();
            widths.sort_by(f64::total_cmp);
            widths
        };
        assert_eq!(widths(session.doc()), vec![10.0, 10.0, 20.0, 20.0]);

        session.edit_local_sketch(&id, json!({"points": {"b": [30, 0], "c": [30, 10]}}).as_object().unwrap()).unwrap();
        assert_eq!(widths(session.doc()), vec![15.0, 15.0, 30.0, 30.0]);
        session.undo().unwrap();
        assert_eq!(widths(session.doc()), vec![10.0, 10.0, 20.0, 20.0]);
        session.redo().unwrap();
        assert_eq!(widths(session.doc()), vec![15.0, 15.0, 30.0, 30.0]);

        let saved = session.doc().local_sketches()[&id].clone();
        let original = session.doc().clone();
        let mut scratch = DrawingSession::from_document(original.clone()).unwrap();
        scratch.edit_local_sketch(&id, json!({"points": {"b": [40, 0]}}).as_object().unwrap()).unwrap();
        scratch.update_sheet_format(0, "A3", None).unwrap();
        assert_eq!(session.doc().local_sketches(), original.local_sketches(), "scratch edits leave the main session unchanged");
        assert_eq!(session.doc().sheets(), original.sheets());
        let sketch = scratch.doc().local_sketch(&id).unwrap().clone();
        session.replace_local_sketch(&id, sketch).unwrap();
        assert_ne!(session.doc().local_sketches()[&id], saved);
        assert_eq!(session.doc().sheets(), original.sheets(), "only the sketch is transferred");
        session.undo().unwrap();
        assert_eq!(session.doc().local_sketches()[&id], saved);
        session.redo().unwrap();

        session.save().unwrap();
        let saved_json: Value = serde_json::from_str(&read(&path).unwrap()).unwrap();
        assert!(saved_json["sketches"]["fragment1"].is_object());
        assert_eq!(saved_json["sheets"][0]["metadata"][FRAGMENTS_KEY].as_array().unwrap().len(), 2);
        let reopened = DrawingDocument::open(&path).unwrap();
        assert_eq!(widths(&reopened), vec![15.0, 20.0, 30.0, 40.0]);

        let pdf = dir.join("local.pdf");
        write_pdf_files([path.as_path()], None, None, &pdf, PdfOverrides::default()).unwrap();
        let bytes = fs::read(&pdf).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        assert_eq!(bytes, {
            let second = dir.join("second.pdf");
            write_pdf_files([path.as_path()], None, None, &second, PdfOverrides::default()).unwrap();
            fs::read(second).unwrap()
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn empty_local_fragment_and_invalid_edits_keep_the_document() {
        let dir = temp_dir("local-fragment-errors");
        let path = dir.join("empty.drawing.json");
        let mut session = DrawingSession::new_empty(&path).unwrap();
        let empty = session.create_local_sketch().unwrap();
        session.place_local_fragment(0, &empty, [20., 20.], 1.0).unwrap();
        let preview = DrawingPreview::default().render(session.doc()).unwrap();
        assert!(preview.pages[0].strokes.is_empty());

        let geometry = session.create_local_sketch().unwrap();
        session
            .edit_local_sketch(
                &geometry,
                json!({"points": {"a": [0, 0], "b": [10, 0]}, "lines": {"ab": {"from": "a", "to": "b"}}}).as_object().unwrap(),
            )
            .unwrap();
        let before = session.doc().local_sketches().clone();
        let error = session
            .edit_local_sketch(
                &geometry,
                json!({"add_constraints": [
                    {"type": "distance", "points": ["a", "b"], "value": 10},
                    {"type": "horizontal", "line": "ab"},
                    {"type": "vertical", "line": "ab"}
                ]})
                .as_object()
                .unwrap(),
            )
            .unwrap_err();
        assert!(error.contains("conflict") || error.contains("constraints"), "{error}");
        assert_eq!(session.doc().local_sketches(), &before);
        assert!(session.place_local_fragment(0, "missing", [0., 0.], 1.0).is_err());
        assert!(session.place_local_fragment(0, &geometry, [0., 0.], 0.0).is_err());
        assert_eq!(session.doc().local_fragments(0).unwrap().len(), 1);
        assert_eq!(session.doc().local_sketches(), &before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_fragment_expressions_validate_and_render_alike() {
        let dir = temp_dir("local-fragment-expressions");
        let path = dir.join("expressions.drawing.json");
        let mut session = DrawingSession::new_empty(&path).unwrap();
        let id = session.create_local_sketch().unwrap();
        session
            .edit_local_sketch(
                &id,
                json!({
                    "points": {"o": [0, 0]},
                    "circles": {"c": {"center": "o", "diameter": "2 * 5"}}
                })
                .as_object()
                .unwrap(),
            )
            .unwrap();
        session.place_local_fragment(0, &id, [10., 20.], 1.0).unwrap();
        let preview = DrawingPreview::default().render(session.doc()).unwrap();
        let radius = preview.pages[0]
            .strokes
            .iter()
            .find_map(|stroke| match stroke.geometry {
                mcadr_drawing::pdf::Geometry::Arc { radius_mm, .. } => Some(radius_mm),
                _ => None,
            })
            .unwrap();
        assert_eq!(radius, 5.0);

        let before = session.doc().clone();
        let error = session.edit_local_sketch(&id, json!({"circles": {"c": {"diameter": "missing * 2"}}}).as_object().unwrap()).unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(session.doc().local_sketches(), before.local_sketches());
        assert_eq!(session.doc().sheets(), before.sheets());
        assert!(session.save().is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_fragment_patterns_render_and_skip_construction() {
        let dir = temp_dir("local-fragment-patterns");
        let path = dir.join("patterns.drawing.json");
        let mut session = DrawingSession::new_empty(&path).unwrap();
        let id = session.create_local_sketch().unwrap();
        session
            .edit_local_sketch(
                &id,
                json!({
                    "points": {"a": [0, 0], "b": [10, 0], "c": [10, 10], "d": [0, 10]},
                    "lines": {
                        "ab": {"from": "a", "to": "b"},
                        "bc": {"from": "b", "to": "c"},
                        "cd": {"from": "c", "to": "d"},
                        "da": {"from": "d", "to": "a"},
                        "guide": {"from": "a", "to": "c", "construction": true}
                    },
                    "groups": {"cell": ["ab", "bc", "cd", "da"]},
                    "patterns": {"copies": {"of": "cell", "step": [[20.0, 0.0], [0.0, 0.0]], "count": [2.0, 1.0]}}
                })
                .as_object()
                .unwrap(),
            )
            .unwrap();
        session.place_local_fragment(0, &id, [0., 0.], 1.0).unwrap();
        let preview = DrawingPreview::default().render(session.doc()).unwrap();
        let lines: Vec<[f64; 4]> = preview.pages[0]
            .strokes
            .iter()
            .filter_map(|stroke| match stroke.geometry {
                mcadr_drawing::pdf::Geometry::Line { from, to } => Some([from[0], from[1], to[0], to[1]]),
                _ => None,
            })
            .collect();
        assert_eq!(lines.len(), 8, "two copies of the four profile lines; construction skipped");
        assert!(lines.iter().all(|[a, b, c, d]| (a - c).abs() == 10.0 || (b - d).abs() == 10.0));
        assert!(lines.iter().all(|[a, _, c, _]| *a >= 0.0 && *c < 40.0));
        assert!(lines.iter().all(|l| l != &[0.0, 0.0, 10.0, 10.0] && l != &[10.0, 10.0, 0.0, 0.0]), "construction line is not drawn");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn projected_and_reoriented_views_may_extend_above_top_only() {
        use super::super::ProjectionDirection::{Front, Top};
        use super::super::ProjectionSide::{Above, Below, Left, Right};

        let dir = temp_dir("overflow-top");
        fs::write(
            dir.join("part.json"),
            json!({
                "format": "datum/1",
                "features": [{"name": "body", "op": "prism", "polygon": [[0, 0], [40, 0], [40, 20], [0, 20]], "z0": 0, "z1": 10}]
            })
            .to_string(),
        )
        .unwrap();
        let write = |name: &str, direction: &str, origin: [f64; 2]| {
            let path = dir.join(format!("{name}.drawing.json"));
            let drawing = json!({
                "format": "datum-drawing/1",
                "source": "part.json",
                "sheets": [{
                    "name": "sheet", "op": "drawing_sheet", "inputs": ["body"], "standard": "ESKD", "format": "A4",
                    "metadata": {(VIEWS_KEY): [{"direction": direction, "origin": origin, "scale": 1}]}
                }]
            });
            fs::write(&path, serde_json::to_string_pretty(&drawing).unwrap()).unwrap();
            path
        };

        // A projected view above a parent near the top crosses the sheet top and is accepted.
        let path = write("project-above", "front", [30., 260.]);
        let mut session = DrawingSession::open(&path).unwrap();
        let mut preview = DrawingPreview::default();
        let rendered = preview.render(session.doc()).unwrap();
        let page = &rendered.pages[0];
        let child = session.doc().projected_view(0, page, DimensionView::Front, Above).unwrap();
        let projection = page.prepare_projection(child.direction).unwrap();
        let [_, height] = projection.view_size(&child);
        assert!(child.origin[1] + height > page.sheet.size_mm[1], "projected view must cross the top: {:?}", child.origin);
        session.add_view(0, child, None).unwrap();
        let added = preview.render(session.doc()).unwrap();
        assert_eq!(added.pages[0].views.len(), 2, "projected view above the top must render");
        assert!(session.is_modified());
        session.undo().unwrap();
        assert_eq!(session.doc().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().len(), 1);
        session.redo().unwrap();
        session.save().unwrap();
        assert_eq!(DrawingSession::open(&path).unwrap().doc().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().len(), 2);

        // Left, right and bottom projections keep failing without changing the document.
        for (name, side, origin) in [("project-below", Below, [30., 20.]), ("project-left", Left, [5., 150.]), ("project-right", Right, [160., 150.])]
        {
            let path = write(name, "front", origin);
            let doc = DrawingDocument::open(&path).unwrap();
            let rendered = preview.render(&doc).unwrap();
            let page = &rendered.pages[0];
            assert!(doc.projected_view(0, page, DimensionView::Front, side).is_err(), "{name} projection must be rejected");
        }

        // Reorienting a base view whose contour grows above the top is accepted with undo/redo.
        let path = write("orient-top", "front", [30., 285.]);
        let mut session = DrawingSession::open(&path).unwrap();
        session.orient_view(0, DimensionView::Front, Top, &mut preview, &|_| None).unwrap();
        let turned = preview.render(session.doc()).unwrap();
        let view = turned.pages[0].views[0].clone();
        assert_eq!(view.direction, Top);
        assert!(view.origin[1] + turned.pages[0].targets[&view.key()].size[1] > turned.pages[0].sheet.size_mm[1]);
        session.undo().unwrap();
        assert_eq!(preview.render(session.doc()).unwrap().pages[0].views[0].direction, Front);
        session.redo().unwrap();
        assert_eq!(preview.render(session.doc()).unwrap().pages[0].views[0].direction, Top);

        // Growing past the right edge is still rejected and leaves no history.
        let path = write("orient-right", "left", [180., 150.]);
        let mut session = DrawingSession::open(&path).unwrap();
        let before = session.doc().sheets().to_vec();
        let error = session.orient_view(0, DimensionView::Left, Front, &mut preview, &|_| None).unwrap_err();
        assert!(error.contains("outside the sheet") || error.contains("does not fit"), "right overflow error: {error}");
        assert!(!session.is_modified());
        assert!(!session.can_undo());
        assert_eq!(session.doc().sheets(), before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drawing_save_rejects_invalid_without_partial_file() {
        let dir = temp_dir("drawing-save-invalid");
        let path = dir.join("drawing.drawing.json");
        let bytes = include_str!("../../../../tests/drawings/standalone.drawing.json").as_bytes().to_vec();
        fs::write(&path, &bytes).unwrap();
        let mut doc = DrawingDocument::open(&path).unwrap();
        doc.sheets_mut()[0].insert("op".into(), json!("prism"));
        let error = doc.save().unwrap_err();
        assert!(error.contains("drawing_sheet"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
