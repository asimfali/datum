//! Placement on independent drawings. Each preview belongs to one evaluated output.
use super::*;
use crate::app::OpenModel;
use crate::camera::Camera;
use crate::i18n::I18n;
use mcadr_drawing::dimension::LinearDirection;
use mcadr_drawing::hatch::{hatch_regions, nominal_text_masks};
#[cfg(test)]
use mcadr_math::Vec3;
use mcadr_model::drawing::ProjectionSide as Side;
use mcadr_model::drawing::dimensions::Anchor;
use mcadr_model::drawing::{
    DrawingView as View, HalfSectionSide, Lookup, ProjectionPreview, SectionKind, SectionPreview, SectionSupports, SectionView, SupportError,
    ViewChoicePlane, ViewChoices, ViewReference, ViewSource, expected_section_side,
};
use std::sync::mpsc::{Receiver, TryRecvError};

struct Outputs {
    path: PathBuf,
    levels: Vec<String>,
    level: Option<String>,
    choices: Vec<(String, ViewSource, mcadr_graph::ValueRef)>,
    work_planes: BTreeMap<String, ViewChoicePlane>,
    selected: usize,
}

enum LoadCamera {
    Keep,
    Clear,
    Model { camera: Camera, path: PathBuf },
}

struct Load {
    path: PathBuf,
    level: Option<String>,
    part: Option<String>,
    output: Option<String>,
    camera: LoadCamera,
    models: Option<OpenModels>,
}

impl Load {
    fn new(path: PathBuf) -> Self {
        Self { path, level: None, part: None, output: None, camera: LoadCamera::Clear, models: None }
    }

    fn from_model(path: PathBuf, model: &OpenModel) -> Self {
        Self {
            path,
            level: model.level.clone(),
            part: model.part.clone(),
            output: model.output.clone(),
            camera: LoadCamera::Model { camera: model.camera, path: model.path.clone() },
            models: None,
        }
    }

    fn level(path: PathBuf, level: Option<String>) -> Self {
        Self { path, level, part: None, output: None, camera: LoadCamera::Keep, models: None }
    }
}

#[derive(Default)]
struct Source {
    outputs: Option<Outputs>,
    pending: Option<Receiver<Result<Outputs, String>>>,
    initial: Option<PathBuf>,
    current: Option<PathBuf>,
    model_path: Option<PathBuf>,
    camera: Option<Camera>,
    pending_direction: Option<ProjectionDirection>,
    pending_pick: Option<DirectionPick>,
    reset: bool,
    pick_error: Option<SupportError>,
    isolation: Option<Box<crate::app::Isolation>>,
    started: bool,
    open: Vec<OpenModel>,
}

impl Source {
    fn load(&mut self, ctx: egui::Context, drawing: PathBuf, load: Load, models: OpenModels) {
        let Load { path, level, part, output, camera, .. } = load;
        match camera {
            LoadCamera::Keep => {
                self.pending_direction = None;
            }
            LoadCamera::Clear => {
                self.camera = None;
                self.model_path = None;
                self.pending_direction = Some(ProjectionDirection::Front);
            }
            LoadCamera::Model { camera, path: model } => {
                self.camera = Some(camera);
                self.model_path = Some(model);
                self.pending_direction = Some(camera_direction(&camera));
            }
        }
        self.current = Some(path.clone());
        self.reset = true;
        self.isolation = None;
        self.pick_error = None;
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending = Some(rx);
        self.outputs = None;
        std::thread::spawn(move || {
            let result = (|| {
                let disk;
                let doc = if let Some(doc) = models.lookup(&path) {
                    doc
                } else {
                    disk = mcadr_model::parse_doc(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
                    &disk
                };
                let levels: Vec<String> = doc.levels.keys().cloned().collect();
                let level = level.filter(|name| levels.contains(name));
                let ViewChoices { outputs: choices, planes } = ViewSource::choices(&drawing, &path, doc, level.as_deref())?;
                let selected = output
                    .and_then(|name| choices.iter().position(|(choice, _, _)| choice == &name))
                    .or_else(|| {
                        let part = part.as_deref()?;
                        let graph = doc.graph(level.as_deref()).ok()?;
                        let bodies: Vec<String> =
                            mcadr_model::levels::bodies(&graph).into_iter().filter(|(begun, _)| begun == part).map(|(_, last)| last).collect();
                        choices.iter().position(|(choice, _, _)| bodies.contains(choice))
                    })
                    .unwrap_or(0);
                let work_planes = planes.into_iter().map(|plane| (plane.name.clone(), plane)).collect();
                Ok(Outputs { path, levels, level, choices, work_planes, selected })
            })();
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    fn take_direction(&mut self) -> Option<ProjectionDirection> {
        self.pending_direction.take()
    }

    fn take_reset(&mut self) -> bool {
        std::mem::take(&mut self.reset)
    }

    fn apply_pick(&mut self, pick: DirectionPick) -> Result<(ProjectionDirection, Option<ViewReference>, Option<ViewReference>), SupportError> {
        match self.pick_direction(pick) {
            Ok(result) => {
                self.isolation = None;
                self.pick_error = None;
                Ok(result)
            }
            Err(error) => {
                self.pick_error = Some(error);
                Err(error)
            }
        }
    }

    fn take_pick(&mut self) -> Option<DirectionPick> {
        self.pending_pick.take()
    }

    fn pick_direction(&self, pick: DirectionPick) -> Result<(ProjectionDirection, Option<ViewReference>, Option<ViewReference>), SupportError> {
        let out = self.outputs.as_ref().ok_or(SupportError::MissingFace)?;
        let (name, _, value) = out.choices.get(out.selected).ok_or(SupportError::MissingFace)?;
        match pick {
            DirectionPick::Cube(d) => Ok((ProjectionDirection::from_cube(d), None, None)),
            DirectionPick::Origin(base) => Ok((ProjectionDirection::from_plane(&base.plane()), None, None)),
            DirectionPick::Work(name) => {
                let plane = out.work_planes.get(&name).ok_or(SupportError::MissingPlane)?;
                Ok((plane.direction, None, Some(plane.reference)))
            }
            DirectionPick::Face { body, face, .. } => {
                if !body.is_empty() && body != *name {
                    return Err(SupportError::WrongBody);
                }
                let body = value.body().ok_or(SupportError::MissingFace)?;
                let direction = ViewReference(face).direction(body)?;
                Ok((direction, Some(ViewReference(face)), None))
            }
        }
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        lang: &I18n,
        pick: impl FnOnce(Option<PathBuf>) -> Option<PathBuf>,
        drawing: &Path,
        models: &mut impl FnMut() -> OpenModels,
    ) -> Result<(), String> {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    self.outputs = Some(result?);
                }
                Err(TryRecvError::Empty) => {
                    ui.spinner();
                }
                Err(e) => {
                    self.pending = None;
                    return Err(e.to_string());
                }
            }
        }
        let mut load: Option<Load> = None;
        let mut plane_pick: Option<DirectionPick> = None;
        if !self.started {
            self.started = true;
            let captured = models();
            let selection = match self.initial.take() {
                Some(path) => match captured.find_open(&path) {
                    Some(model) => Some(Load::from_model(path, model)),
                    None => Some(Load::new(path)),
                },
                None => captured.default_model().map(|model| Load::from_model(model.path.clone(), model)),
            };
            self.open = captured.open_models().to_vec();
            if let Some(mut selection) = selection {
                selection.models = Some(captured);
                load = Some(selection);
            }
        }
        if ui.button(lang.t("drawing-source-file", "Choose model…")).clicked()
            && let Some(path) = pick(drawing.parent().map(Path::to_owned))
        {
            let captured = models();
            let mut selection = match captured.find_open(&path) {
                Some(model) => Load::from_model(path, model),
                None => Load::new(path),
            };
            selection.models = Some(captured);
            load = Some(selection);
        }
        if !self.open.is_empty() {
            let current = self.current.as_ref().or_else(|| self.outputs.as_ref().map(|out| &out.path));
            ui.label(lang.t("drawing-source-open", "Open models"));
            egui::ComboBox::from_id_salt("open-model")
                .selected_text(current.and_then(|path| path.file_name()).unwrap_or_default().to_string_lossy())
                .show_ui(ui, |ui| {
                    for model in &self.open {
                        let name = model.path.file_name().unwrap_or_default().to_string_lossy();
                        let selected = self.model_path.as_deref() == Some(model.path.as_path());
                        if ui.selectable_label(selected, name).on_hover_text(model.path.display().to_string()).clicked() {
                            load = Some(Load::from_model(model.path.clone(), model));
                            ui.close();
                        }
                    }
                });
        }
        if let Some(out) = &mut self.outputs {
            if self.open.is_empty() {
                ui.label(out.path.file_name().unwrap_or_default().to_string_lossy()).on_hover_text(out.path.display().to_string());
            }
            if !out.levels.is_empty() {
                let root = lang.t("drawing-source-base", "Base model");
                egui::ComboBox::from_id_salt("level").selected_text(out.level.as_deref().unwrap_or(root)).show_ui(ui, |ui| {
                    for name in std::iter::once(None).chain(out.levels.iter().map(Some)) {
                        if ui.selectable_label(out.level.as_ref() == name, name.map_or(root, String::as_str)).clicked() {
                            load = Some(Load::level(out.path.clone(), name.cloned()));
                            ui.close();
                        }
                    }
                });
            }
            if let Some((name, _, _)) = out.choices.get(out.selected) {
                let before = out.selected;
                egui::ComboBox::from_id_salt("body").selected_text(name).show_ui(ui, |ui| {
                    for (i, (name, _, _)) in out.choices.iter().enumerate() {
                        ui.selectable_value(&mut out.selected, i, name);
                    }
                });
                if out.selected != before {
                    self.reset = true;
                    self.pick_error = None;
                }
                if ui.button(lang.t("drawing-direction-3d", "Direction from 3D")).clicked() {
                    let (name, source, value) = &out.choices[out.selected];
                    self.isolation =
                        Some(Box::new(crate::app::Isolation::from_output(value, name, source.level.as_deref(), self.camera.unwrap_or_default())));
                    ui.ctx().request_repaint();
                }
            } else {
                ui.label(lang.t("drawing-no-body", "No bodies in this configuration."));
            }
            if let Some(pick) = placement::plane_menu(ui, lang, out.work_planes.keys().map(String::as_str)) {
                plane_pick = Some(pick);
            }
        }
        if plane_pick.is_some() {
            self.pending_pick = plane_pick;
        }
        if let Some(mut load) = load {
            let sources = match load.models.take() {
                Some(models) => models,
                None => models(),
            };
            self.load(ui.ctx().clone(), drawing.to_owned(), load, sources);
        }
        Ok(())
    }
}

struct Draft {
    sheet: String,
    view: View,
    output: mcadr_graph::ValueRef,
    projection: Arc<ProjectionPreview>,
    source: Option<ViewSource>,
}

pub(super) struct Command {
    source: Option<Source>,
    direction: Option<ProjectionDirection>,
    support: Option<ViewReference>,
    plane: Option<ViewReference>,
    draft: Option<Draft>,
    error: Option<String>,
    instance: Option<u32>,
    section: Option<SectionState>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionSupportMode {
    Axis,
    Anchors,
}

struct SectionState {
    mode: SectionSupportMode,
    anchors: Vec<Anchor>,
    offset: f64,
    offset_text: String,
    offset_valid: bool,
    direction: ProjectionDirection,
    kind: SectionKind,
    rotation_deg: f64,
    rotation_text: String,
    half_side: HalfSectionSide,
    cache_key: Option<SectionCacheKey>,
    preview: Option<Result<Arc<SectionPreview>, SupportError>>,
    draft: Option<SectionDraft>,
    error: Option<SupportError>,
}

impl Default for SectionState {
    fn default() -> Self {
        Self {
            mode: SectionSupportMode::Axis,
            anchors: Vec::new(),
            offset: 0.0,
            offset_text: "0".into(),
            offset_valid: true,
            direction: ProjectionDirection::Top,
            kind: SectionKind::Full,
            rotation_deg: 0.0,
            rotation_text: "0".into(),
            half_side: HalfSectionSide::Right,
            cache_key: None,
            preview: None,
            draft: None,
            error: None,
        }
    }
}

fn section_offset_bits(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

#[derive(Clone, PartialEq)]
struct SectionCacheKey {
    sheet: String,
    parent: DimensionView,
    parent_direction: ProjectionDirection,
    supports: SectionSupports,
    offset_bits: u64,
    direction: ProjectionDirection,
    kind: SectionKind,
    rotation_bits: u64,
    half_side: HalfSectionSide,
    page_generation: u64,
}

struct SectionDraft {
    sheet: String,
    view: View,
    preview: Arc<SectionPreview>,
}

impl SectionState {
    fn clear_preview(&mut self) {
        self.cache_key = None;
        self.preview = None;
        self.draft = None;
    }
}

impl Command {
    fn new(derived: bool, initial: Option<PathBuf>) -> Self {
        Self {
            source: (!derived).then_some(Source { initial, ..Default::default() }),
            direction: (!derived).then_some(ProjectionDirection::Front),
            support: None,
            plane: None,
            draft: None,
            error: None,
            instance: None,
            section: None,
        }
    }

    fn new_section() -> Self {
        Self {
            source: None,
            direction: None,
            support: None,
            plane: None,
            draft: None,
            error: None,
            instance: None,
            section: Some(SectionState::default()),
        }
    }

    fn apply_pick(&mut self, pick: DirectionPick) -> bool {
        let result = match self.source.as_mut() {
            Some(source) => source.apply_pick(pick),
            None => return false,
        };
        match result {
            Ok((direction, support, plane)) => {
                self.direction = Some(direction);
                self.support = support;
                self.plane = plane;
                self.draft = None;
                self.error = None;
                true
            }
            Err(_) => false,
        }
    }

    pub(super) fn placing(&self, parent: Option<View>) -> bool {
        self.source.is_some() || self.draft.is_some() || parent.is_some() || self.section.is_some() && parent.is_some()
    }

    fn prepare(&mut self, page: &DrawingPage, parent: Option<View>, id: u32, scale: Option<f64>, page_generation: u64) -> Result<(), String> {
        if self.section.is_some() {
            return self.prepare_section(page, parent, id, scale, page_generation);
        }
        let Some(direction) = self.direction else {
            if self.source.is_some() {
                self.draft = None;
            }
            return Ok(());
        };
        self.prepare_direction(page, parent, id, scale, direction)
    }

    fn prepare_section(&mut self, page: &DrawingPage, parent: Option<View>, id: u32, scale: Option<f64>, page_generation: u64) -> Result<(), String> {
        let Some(state) = self.section.as_mut() else { return Ok(()) };
        if !state.offset_valid {
            state.draft = None;
            return Ok(());
        }
        let Some(parent) = parent else {
            state.draft = None;
            state.error = None;
            state.clear_preview();
            return Ok(());
        };
        if parent.is_section()
            || !matches!(
                parent.direction,
                ProjectionDirection::Front | ProjectionDirection::Back | ProjectionDirection::Left | ProjectionDirection::Right
            )
        {
            state.draft = None;
            state.error = Some(SupportError::UnsupportedParent);
            return Ok(());
        }
        if page.lost_supports.contains_key(&parent.key()) {
            state.draft = None;
            state.error = Some(SupportError::ParentSupportLost);
            state.clear_preview();
            return Ok(());
        }
        let supports = match state.mode {
            SectionSupportMode::Axis => SectionSupports::Axis,
            SectionSupportMode::Anchors => {
                if state.anchors.len() < 2 {
                    state.draft = None;
                    state.error = None;
                    state.clear_preview();
                    return Ok(());
                }
                SectionSupports::Anchors { anchors: [state.anchors[0].clone(), state.anchors[1].clone()] }
            }
        };
        let section = SectionView {
            supports: supports.clone(),
            offset: state.offset,
            letter: None,
            kind: state.kind,
            rotation_deg: state.rotation_deg,
            half_side: state.half_side,
        };
        let key = SectionCacheKey {
            sheet: page.name.clone(),
            parent: parent.key(),
            parent_direction: parent.direction,
            supports,
            offset_bits: section_offset_bits(state.offset),
            direction: state.direction,
            kind: state.kind,
            rotation_bits: section_offset_bits(state.rotation_deg),
            half_side: state.half_side,
            page_generation,
        };
        if state.cache_key.as_ref() != Some(&key) || state.preview.is_none() {
            state.preview = Some(page.prepare_section(&parent, &section, state.direction));
            state.cache_key = Some(key);
        }
        let Some(prepared) = state.preview.as_ref().cloned() else { return Ok(()) };
        match prepared {
            Ok(preview) => {
                state.error = None;
                let scale = scale.unwrap_or(parent.scale);
                let view = View {
                    id: Some(id),
                    direction: state.direction,
                    scale,
                    parent: Some(parent.key()),
                    section: Some(section),
                    auxiliary: None,
                    local: None,
                    detail: None,
                    legacy_key: None,
                    side: expected_section_side(state.direction),
                    origin: [0.; 2],
                    support: None,
                    plane: None,
                    detached: false,
                };
                state.draft = Some(SectionDraft { sheet: page.name.clone(), view, preview });
            }
            Err(reason) => {
                state.error = Some(reason);
                state.draft = None;
            }
        }
        Ok(())
    }

    fn pick_section_supports(
        &mut self,
        page: &DrawingPage,
        parent: Option<&View>,
        painter: &egui::Painter,
        point: &impl Fn([f64; 2]) -> Pos2,
        hover: Option<Pos2>,
        click: Option<Pos2>,
    ) {
        let Some(state) = self.section.as_mut() else { return };
        if state.mode != SectionSupportMode::Anchors {
            return;
        }
        let Some(parent) = parent else { return };
        let Some(geometry) = page.dimension_views.get(&parent.key()) else { return };
        let targets: Vec<_> = geometry.targets(LinearDirection::Aligned).collect();
        let pointer = click.or(hover);
        let mut nearest: Option<(usize, f32)> = None;
        for (index, (id, kind, positions)) in targets.iter().enumerate() {
            let pos = point(positions[0]);
            let anchor_id = format!("{id:?}");
            let selected = state.anchors.iter().any(|anchor| anchor.id == anchor_id && anchor.kind == *kind);
            if selected {
                painter.circle_filled(pos, 5.0, SELECTED);
                painter.circle_stroke(pos, 6.0, egui::Stroke::new(1.0, SELECTED));
            } else {
                painter.circle_filled(pos, 3.0, SELECTED);
            }
            if let Some(pointer) = pointer {
                let distance = pointer.distance_sq(pos);
                if distance < super::dimensions::PICK_RADIUS_SQ && nearest.is_none_or(|(_, best)| distance < best) {
                    nearest = Some((index, distance));
                }
            }
        }
        if let Some((index, _)) = nearest {
            let (_, _, positions) = targets[index];
            painter.circle_stroke(point(positions[0]), 6.0, egui::Stroke::new(2.0, SELECTED));
        }
        if click.is_some()
            && state.anchors.len() < 2
            && let Some((index, _)) = nearest
        {
            let (id, kind, _) = targets[index];
            state.anchors.push(Anchor { id: format!("{id:?}"), kind });
            state.error = None;
            state.clear_preview();
        }
    }

    fn section_controls(&mut self, ui: &mut egui::Ui, lang: &I18n, parent: Option<&View>) {
        let Some(state) = self.section.as_mut() else { return };
        let Some(parent) = parent else {
            ui.label(lang.t("drawing-section-parent", "Select a parent view on the sheet"));
            return;
        };
        ui.strong(dimensions::view_label(lang, parent.key()));
        ui.horizontal_wrapped(|ui| {
            ui.label(lang.t("drawing-section-support", "Trace"));
            if ui.selectable_label(state.mode == SectionSupportMode::Axis, lang.t("drawing-section-along-axis", "Along view axis")).clicked() {
                state.mode = SectionSupportMode::Axis;
                state.anchors.clear();
                state.error = None;
                state.clear_preview();
            }
            if ui.selectable_label(state.mode == SectionSupportMode::Anchors, lang.t("drawing-section-two-supports", "Two supports")).clicked() {
                state.mode = SectionSupportMode::Anchors;
                state.anchors.clear();
                state.error = None;
                state.clear_preview();
            }
        });
        if state.mode == SectionSupportMode::Anchors && state.anchors.len() < 2 {
            if state.anchors.is_empty() {
                ui.label(lang.t("drawing-section-first-support", "Click the first support on the parent view · Esc to cancel"));
            } else {
                ui.label(lang.t("drawing-section-second-support", "Click the second support on the same horizontal line"));
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(lang.t("drawing-section-side", "View from"));
            for (direction, key, text) in [
                (ProjectionDirection::Top, "drawing-section-from-plus-z", "From +Z"),
                (ProjectionDirection::Bottom, "drawing-section-from-minus-z", "From −Z"),
            ] {
                if ui.selectable_label(state.direction == direction, lang.t(key, text)).clicked() && state.direction != direction {
                    state.direction = direction;
                    state.error = None;
                    state.clear_preview();
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(lang.t("drawing-section-kind", "Mode"));
            for (kind, label) in [
                (SectionKind::Full, lang.t("drawing-section-kind-full", "Full section")),
                (SectionKind::Removed, lang.t("drawing-section-kind-removed", "Removed section")),
                (SectionKind::Superimposed, lang.t("drawing-section-kind-superimposed", "Superimposed section")),
                (SectionKind::HalfView, lang.t("drawing-section-kind-half-view", "Half view / section")),
            ] {
                if ui.selectable_label(state.kind == kind, label).clicked() && state.kind != kind {
                    state.kind = kind;
                    state.error = None;
                    state.clear_preview();
                }
            }
        });
        if state.kind == SectionKind::HalfView {
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.t("drawing-section-half-side", "Cut half"));
                for (side, label) in [
                    (HalfSectionSide::Right, lang.t("drawing-section-half-right", "Right / bottom")),
                    (HalfSectionSide::Left, lang.t("drawing-section-half-left", "Left / top")),
                ] {
                    if ui.selectable_label(state.half_side == side, label).clicked() && state.half_side != side {
                        state.half_side = side;
                        state.error = None;
                        state.clear_preview();
                    }
                }
            });
        }
        if state.kind.is_cut_only() {
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.t("drawing-section-rotation", "Rotation, °"));
                let response = ui.add(egui::TextEdit::singleline(&mut state.rotation_text).id_salt("drawing-section-rotation").desired_width(64.0));
                let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let apply = ui.button(lang.t("drawing-section-offset-apply", "Apply")).clicked();
                if enter || apply {
                    match state.rotation_text.trim().parse::<f64>() {
                        Ok(value) if value.is_finite() => {
                            state.rotation_deg = value;
                            state.error = None;
                            state.clear_preview();
                        }
                        _ => {
                            state.error = Some(SupportError::InvalidOffset);
                            state.clear_preview();
                        }
                    }
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(lang.t("drawing-section-offset", "Offset, mm"));
            let response = ui.add(egui::TextEdit::singleline(&mut state.offset_text).id_salt("drawing-section-offset").desired_width(72.0));
            let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let apply = ui.button(lang.t("drawing-section-offset-apply", "Apply")).clicked();
            if enter || apply {
                match state.offset_text.trim().parse::<f64>() {
                    Ok(value) if value.is_finite() => {
                        state.offset = value;
                        state.offset_valid = true;
                        state.error = None;
                        state.clear_preview();
                    }
                    _ => {
                        state.offset_valid = false;
                        state.error = Some(SupportError::InvalidOffset);
                        state.clear_preview();
                    }
                }
            }
        });
    }

    /// Derive the projection side from the pointer while the direction is automatic.
    fn auto_prepare(&mut self, page: &DrawingPage, parent: Option<View>, id: u32, scale: Option<f64>, at: [f64; 2]) -> Result<(), String> {
        if self.source.is_some() || self.direction.is_some() {
            return Ok(());
        }
        let Some(parent) = parent else {
            self.draft = None;
            return Ok(());
        };
        let Some(size) = page.targets.get(&parent.key()).map(|target| target.size) else {
            self.draft = None;
            return Ok(());
        };
        let Some(direction) = cursor_direction(&parent, size, at) else {
            self.draft = None;
            return Ok(());
        };
        self.prepare_direction(page, Some(parent), id, scale, direction)
    }

    fn prepare_direction(
        &mut self,
        page: &DrawingPage,
        parent: Option<View>,
        id: u32,
        scale: Option<f64>,
        direction: ProjectionDirection,
    ) -> Result<(), String> {
        let (output, source, parent) = if let Some(source) = &self.source {
            let Some((_, source, value)) = source.outputs.as_ref().and_then(|out| out.choices.get(out.selected)) else {
                self.draft = None;
                return Ok(());
            };
            (value, Some(source), None)
        } else {
            let Some(parent) = parent.filter(|p| p.direction.shared_axis(direction).is_some()) else {
                self.draft = None;
                return Ok(());
            };
            let target = page.targets.get(&parent.key()).ok_or("missing parent output")?;
            (&target.value, None, Some(parent))
        };
        let parent_key = parent.as_ref().map(View::key);
        let parent_side = parent.as_ref().and_then(|p| p.direction.side_of(direction));
        let scale_for = |projection: &ProjectionPreview| parent.as_ref().map(|p| p.scale).or(scale).unwrap_or_else(|| projection.initial_scale(page));
        if let Some(draft) = &mut self.draft
            && draft.sheet == page.name
            && Arc::ptr_eq(output, &draft.output)
            && draft.view.direction == direction
            && draft.view.parent == parent_key
            && draft.source.as_ref() == source
        {
            draft.view.id = Some(id);
            draft.view.scale = scale_for(&draft.projection);
            draft.view.support = self.support;
            draft.view.plane = self.plane;
            return Ok(());
        }
        let projection = page.project_body(output.body().ok_or("missing body")?, direction)?;
        let scale = scale_for(&projection);
        let view = View {
            id: Some(id),
            direction,
            scale,
            parent: parent_key,
            legacy_key: None,
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            side: parent_side,
            origin: [0.; 2],
            support: self.support,
            plane: self.plane,
            detached: false,
        };
        self.draft = Some(Draft { sheet: page.name.clone(), view, projection, output: Arc::clone(output), source: source.cloned() });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn preview(
        &mut self,
        page: &DrawingPage,
        parent: Option<View>,
        scale: Option<f64>,
        canvas_scale: f32,
        painter: &egui::Painter,
        fonts: &FontStore,
        screen_colors: &BTreeMap<String, [u8; 3]>,
        point: impl Fn([f64; 2]) -> Pos2,
        at: [f64; 2],
        hover: Option<Pos2>,
        click: Option<Pos2>,
    ) -> Option<View> {
        if self.section.is_some() {
            let before = self.section.as_ref().map_or(0, |state| state.anchors.len());
            self.pick_section_supports(page, parent.as_ref(), painter, &point, hover, click);
            let state = self.section.as_ref()?;
            if state.mode == SectionSupportMode::Anchors && (state.anchors.len() < 2 || state.anchors.len() > before && click.is_some()) {
                return None;
            }
            return self.show(page, painter, fonts, screen_colors, point, at, canvas_scale);
        }
        let result = self.instance.map_or(Ok(()), |id| self.auto_prepare(page, parent, id, scale, at));
        match result {
            Ok(()) => {
                if self.draft.is_some() {
                    self.error = None;
                }
            }
            Err(error) => {
                self.draft = None;
                self.error = Some(error);
            }
        }
        self.show(page, painter, fonts, screen_colors, point, at, canvas_scale)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn show(
        &self,
        page: &DrawingPage,
        painter: &egui::Painter,
        fonts: &FontStore,
        screen_colors: &BTreeMap<String, [u8; 3]>,
        point: impl Fn([f64; 2]) -> Pos2,
        at: [f64; 2],
        canvas_scale: f32,
    ) -> Option<View> {
        if let Some(state) = &self.section {
            let draft = state.draft.as_ref().filter(|draft| draft.sheet == page.name)?;
            let mut view = draft.view.clone();
            draft.preview.center_on(&mut view, at);
            let expected = expected_section_side(view.direction);
            view.side = expected;
            let parent = view.parent.and_then(|key| page.views.iter().find(|candidate| candidate.key() == key));
            let attached = match (view.direction, parent, parent.and_then(|parent| page.view_size(parent))) {
                (ProjectionDirection::Top, Some(parent), Some([_, height])) => at[1] < parent.origin[1] + height / 2.0,
                (ProjectionDirection::Bottom, Some(parent), Some([_, height])) => at[1] > parent.origin[1] + height / 2.0,
                _ => false,
            };
            view.detached = !attached;
            if attached && let (Some(side), Some(parent)) = (expected, parent) {
                view.origin[side.axis()] = parent.origin[side.axis()];
            }
            let valid = draft.preview.fits_placement(page, &view);
            let stroke = placement::preview_stroke(valid);
            for line in draft.preview.view_lines(&view) {
                painter.line_segment(line.map(&point), stroke);
            }
            let regions = draft.preview.hatch_regions(&view);
            let masks = nominal_text_masks(page.sheet.texts.iter());
            for geometry in hatch_regions(&regions, &page.hatch, &masks) {
                match geometry {
                    Geometry::Line { from, to } => {
                        painter.line_segment([point(from), point(to)], stroke);
                    }
                    Geometry::Triangle { points } => {
                        painter.add(egui::Shape::convex_polygon(points.map(&point).to_vec(), stroke.color, egui::Stroke::NONE));
                    }
                    Geometry::Arc { .. } => {}
                }
            }
            if let Some(mark) = draft.preview.section_mark_geometry(page, &view) {
                super::paint_section_mark(painter, fonts, page, screen_colors, &mark, &point, canvas_scale);
            }
            return valid.then_some(view);
        }
        let draft = self.draft.as_ref().filter(|d| d.sheet == page.name)?;
        let mut view = draft.view.clone();
        draft.projection.center_on(&mut view, at);
        if let Some(parent) = view.parent {
            let parent = page.views.iter().find(|v| v.key() == parent)?;
            let axis = parent.direction.shared_axis(view.direction)?;
            view.origin[axis] = parent.origin[axis];
        }
        let valid = draft.projection.fits_placement(page, &view);
        let stroke = placement::preview_stroke(valid);
        for line in draft.projection.view_lines(&view) {
            painter.line_segment(line.map(&point), stroke);
        }
        valid.then_some(view)
    }
}

fn camera_direction(camera: &Camera) -> ProjectionDirection {
    ProjectionDirection::from_frame([camera.right, camera.up, camera.back()])
}

/// The side of the parent bounds the pointer is on, independent of allowed projection links.
fn cursor_side(origin: [f64; 2], size: [f64; 2], at: [f64; 2]) -> Option<Side> {
    let [left, bottom] = origin;
    let right = left + size[0];
    let top = bottom + size[1];
    let dx = if at[0] > right {
        at[0] - right
    } else if at[0] < left {
        at[0] - left
    } else {
        0.
    };
    let dy = if at[1] > top {
        at[1] - top
    } else if at[1] < bottom {
        at[1] - bottom
    } else {
        0.
    };
    if dx == 0. && dy == 0. {
        return None;
    }
    if dx.abs() >= dy.abs() { Some(if dx > 0. { Side::Right } else { Side::Left }) } else { Some(if dy > 0. { Side::Above } else { Side::Below }) }
}

/// First-angle placement: the view seen from the child normal sits opposite that normal on paper.
fn side_direction(parent: ProjectionDirection, side: Side) -> Option<ProjectionDirection> {
    parent.projected(side).ok()
}

pub(super) fn projection_options(parent: ProjectionDirection, lang: &I18n) -> impl Iterator<Item = (ProjectionDirection, &str)> {
    Side::ALL.into_iter().filter_map(move |side| {
        let direction = side_direction(parent, side)?;
        let label = if ProjectionDirection::STANDARD.contains(&direction) {
            super::direction_label(lang, direction)
        } else {
            match side {
                Side::Above => lang.t("drawing-project-above", "Above"),
                Side::Below => lang.t("drawing-project-below", "Below"),
                Side::Left => lang.t("drawing-project-left", "To the left"),
                Side::Right => lang.t("drawing-project-right", "To the right"),
            }
        };
        Some((direction, label))
    })
}

fn cursor_direction(parent: &View, size: [f64; 2], at: [f64; 2]) -> Option<ProjectionDirection> {
    side_direction(parent.direction, cursor_side(parent.origin, size, at)?)
}

fn title(lang: &I18n, derived: bool) -> &str {
    if derived { lang.t("drawing-view-projected", "Projected view") } else { lang.t("drawing-view-create", "Create view") }
}

impl Standalone {
    pub(super) fn orientation_menu(&mut self, ui: &mut egui::Ui, lang: &I18n, models: &mut impl FnMut() -> OpenModels) {
        if !self.preview_ready() || self.command_active() {
            return;
        }
        let Some((page, root)) = self.selected_view().filter(|(_, view)| view.parent.is_none()) else { return };
        let Some(doc) = self.doc() else { return };
        let Some(index) = doc.sheets().iter().position(|sheet| sheet["name"] == page.name) else { return };
        if doc.sheets()[index].get("metadata").and_then(|m| m.get(VIEWS_KEY)).is_none() {
            return;
        }
        let mut chosen = None;
        ui.menu_button(lang.t("drawing-orient", "Base view orientation"), |ui| {
            let source = doc.view_source(index, root.key()).ok().flatten();
            if let Some(path) = source.as_ref().map(|s| s.document.as_path()).or(doc.source())
                && let Some(model) = models().find_open(&doc.path().with_file_name(path))
                && ui.button(lang.t("drawing-orient-camera", "Use model camera")).clicked()
            {
                chosen = Some(camera_direction(&model.camera));
            }
            if ui.button(lang.t("drawing-orient-iso", "Isometric")).clicked() {
                chosen = Some(ProjectionDirection::from_cube([1, -1, 1]));
            }
            for dir in ProjectionDirection::STANDARD {
                if ui.selectable_label(root.direction == dir, super::direction_label(lang, dir)).clicked() {
                    chosen = Some(dir);
                }
            }
            if chosen.is_some() {
                ui.close();
            }
        });
        if let Some(direction) = chosen.filter(|d| *d != root.direction) {
            let sources = models();
            let cache = Arc::clone(&self.preview);
            let _ = self.session_edit(|session| {
                let mut preview = cache.lock().unwrap_or_else(|e| e.into_inner());
                session.orient_view(index, root.key(), direction, &mut preview, &|path| sources.lookup(path))
            });
        }
    }

    pub(crate) fn picking_direction(&self) -> bool {
        self.view.creation.as_ref().and_then(|cmd| cmd.source.as_ref()).is_some_and(|source| source.isolation.is_some())
    }

    pub(crate) fn visible_output(&mut self) -> Option<&mut crate::app::Isolation> {
        if let Some(cmd) = &mut self.view.creation {
            return cmd.source.as_mut().and_then(|source| source.isolation.as_deref_mut());
        }
        self.isolation.as_mut()
    }

    pub(crate) fn cube_direction(&mut self, d: [i8; 3]) -> bool {
        self.pick_direction(DirectionPick::Cube(d))
    }

    pub(crate) fn pick_direction(&mut self, pick: DirectionPick) -> bool {
        self.view.creation.as_mut().is_some_and(|cmd| cmd.apply_pick(pick))
    }

    #[cfg(test)]
    pub(crate) fn creation_active(&self) -> bool {
        self.view.creation.is_some()
    }

    #[cfg(test)]
    pub(crate) fn creation_loaded(&self) -> bool {
        self.view.creation.as_ref().and_then(|cmd| cmd.source.as_ref()).and_then(|source| source.outputs.as_ref()).is_some()
    }

    #[cfg(test)]
    pub(crate) fn creation_direction(&self) -> Option<ProjectionDirection> {
        self.view.creation.as_ref().and_then(|cmd| cmd.direction)
    }

    #[cfg(test)]
    pub(crate) fn creation_draft(&self) -> Option<View> {
        self.view.creation.as_ref().and_then(|cmd| cmd.draft.as_ref()).map(|draft| draft.view.clone())
    }

    /// Whether the active model viewport is the open source of the current "Create view" command.
    pub(crate) fn wants_3d_pick(&self, model: Option<&Path>) -> bool {
        let Some(model) = model else { return false };
        let Some(source) = self.view.creation.as_ref().and_then(|cmd| cmd.source.as_ref()) else { return false };
        if source.outputs.as_ref().is_none_or(|outputs| outputs.choices.is_empty()) {
            return false;
        }
        source.model_path.as_deref() == Some(model)
    }

    /// The source work planes shown in the temporary 3D view while a direction is picked.
    pub(crate) fn work_planes_3d(&self) -> Vec<(String, mcadr_ops::SketchPlane)> {
        self.view
            .creation
            .as_ref()
            .and_then(|cmd| cmd.source.as_ref())
            .and_then(|source| source.outputs.as_ref())
            .map(|outputs| outputs.work_planes.iter().map(|(name, plane)| (name.clone(), plane.plane)).collect())
            .unwrap_or_default()
    }

    pub(super) fn view_toolbar(&mut self, ui: &mut egui::Ui, lang: &I18n) {
        ui.separator();
        ui.label(lang.t("drawing-views", "Views"));
        for derived in [false, true] {
            let active = self.view.creation.as_ref().is_some_and(|cmd| cmd.section.is_none() && cmd.source.is_none() == derived);
            let enabled = self.preview_ready() && self.doc().is_some() && (!derived || self.pages().iter().any(|p| !p.targets.is_empty()));
            let name = title(lang, derived);
            if crate::icons::tile(ui, name, name, active, enabled, |p, c, color| {
                let stroke = Stroke::new(1.4, color);
                let rect = |x, y, w, h| Rect::from_center_size(c + egui::vec2(x, y), egui::vec2(w, h));
                let outline = |r| p.rect_stroke(r, 0., stroke, egui::StrokeKind::Middle);
                if derived {
                    outline(rect(-4., -3., 6., 6.));
                    outline(rect(-4., 5., 6., 3.));
                    outline(rect(4., -3., 3., 6.));
                } else {
                    outline(rect(-1., -1., 11., 9.));
                    p.line_segment([c + egui::vec2(1., 4.), c + egui::vec2(8., 4.)], stroke);
                    p.line_segment([c + egui::vec2(4.5, 0.5), c + egui::vec2(4.5, 7.5)], stroke);
                }
            })
            .clicked()
            {
                self.cancel_command();
                if !active {
                    if !derived {
                        self.clear_selection();
                    }
                    self.isolation = None;
                    let path = self.doc().and_then(|d| d.source()).map(|p| self.path.with_file_name(p));
                    self.view.creation = Some(Command::new(derived, path));
                }
            }
        }
        let active = self.view.creation.as_ref().is_some_and(|cmd| cmd.section.is_some());
        let enabled = self.preview_ready() && self.doc().is_some() && self.pages().iter().any(|p| !p.views.is_empty() || p.body_name.is_some());
        let name = lang.t("drawing-section-tool", "Section contours");
        let hint = lang.t(
            "drawing-section-tool-hint",
            "Section contours with visible edges behind the plane, hatching and designation are shown on the sheet and in the PDF.",
        );
        if crate::icons::tile(ui, name, hint, active, enabled, |p, c, color| {
            let stroke = Stroke::new(1.4, color);
            p.line_segment([c + egui::vec2(-8., 4.), c + egui::vec2(8., 4.)], stroke);
            p.circle_stroke(c + egui::vec2(-4., -3.), 2.5, stroke);
            p.circle_stroke(c + egui::vec2(4., -3.), 2.5, stroke);
        })
        .clicked()
        {
            self.cancel_command();
            if !active {
                self.isolation = None;
                self.view.creation = Some(Command::new_section());
            }
        }
    }

    pub(super) fn creation_panel(
        &mut self,
        ui: &mut egui::Ui,
        lang: &I18n,
        pick: impl FnOnce(Option<PathBuf>) -> Option<PathBuf>,
        models: &mut impl FnMut() -> OpenModels,
    ) {
        let Some(mut cmd) = self.view.creation.take() else { return };
        let is_section = cmd.section.is_some();
        let derived = !is_section && cmd.source.is_none();
        let parent = self.selected_view().map(|(_, v)| v);
        let index = self.selected_sheet();
        let Some(sheet) = self.doc().and_then(|d| d.sheets().get(index)) else { return };
        let Some(page) = self.pages().iter().find(|p| sheet["name"] == p.name) else { return };
        let mut result = Ok(());
        let title = if is_section { lang.t("drawing-section-title", "Section contours") } else { title(lang, derived) };
        egui::CollapsingHeader::new(title).default_open(true).show(ui, |ui| {
            if is_section {
                cmd.section_controls(ui, lang, parent.as_ref());
                return;
            }
            ui.horizontal_wrapped(|ui| {
                if let Some(source) = &mut cmd.source {
                    result = source.controls(ui, lang, pick, &self.path, models);
                    if let Some(error) = source.pick_error {
                        ui.colored_label(ui.visuals().error_fg_color, placement::support_error(lang, error));
                    }
                } else if let Some(parent) = parent.as_ref() {
                    ui.strong(dimensions::view_label(lang, parent.key()));
                    if cmd.direction.is_some_and(|d| parent.direction.shared_axis(d).is_none()) {
                        cmd.direction = None;
                    }
                } else {
                    ui.label(lang.t("drawing-view-select", "Select a view on the sheet"));
                    return;
                }
                if let Some(parent) = parent.as_ref().filter(|_| derived) {
                    for (dir, label) in projection_options(parent.direction, lang) {
                        ui.selectable_value(&mut cmd.direction, Some(dir), label);
                    }
                } else {
                    for dir in ProjectionDirection::STANDARD {
                        if ui.selectable_value(&mut cmd.direction, Some(dir), super::direction_label(lang, dir)).clicked() {
                            cmd.support = None;
                            cmd.plane = None;
                            if let Some(source) = &mut cmd.source {
                                source.pick_error = None;
                            }
                        }
                    }
                }
                if let Some(direction) = cmd.direction.filter(|direction| !derived && !ProjectionDirection::STANDARD.contains(direction)) {
                    ui.selectable_value(&mut cmd.direction, Some(direction), super::direction_label(lang, direction));
                }
                if cmd.direction.is_some() && cmd.source.as_ref().is_none_or(|s| s.outputs.as_ref().is_some_and(|o| !o.choices.is_empty())) {
                    ui.label(lang.t("drawing-view-place", "Click to place · Esc to cancel"));
                }
            });
        });
        let reset = !is_section && cmd.source.as_mut().is_some_and(Source::take_reset);
        let direction = if is_section { None } else { cmd.source.as_mut().and_then(Source::take_direction) };
        if reset {
            cmd.support = None;
            cmd.plane = None;
            cmd.draft = None;
        }
        if let Some(direction) = direction {
            cmd.direction = Some(direction);
            cmd.support = None;
            cmd.plane = None;
            cmd.draft = None;
        }
        if let Some(pick) = cmd.source.as_mut().and_then(Source::take_pick) {
            cmd.apply_pick(pick);
        }
        let result = result.and_then(|_| {
            let id = self.doc().ok_or("missing drawing")?.next_view_id(index)?;
            cmd.instance = Some(id);
            if !is_section && derived && cmd.direction.is_none() {
                if parent.is_none()
                    || cmd.draft.as_ref().is_some_and(|draft| draft.sheet != page.name || draft.view.parent != parent.as_ref().map(View::key))
                {
                    cmd.draft = None;
                }
                Ok(())
            } else {
                cmd.prepare(page, parent.clone(), id, self.view.scale, self.pages_generation)
            }
        });
        if let Err(error) = result {
            cmd.draft = None;
            cmd.error = Some(error);
        } else if cmd.draft.is_some() {
            cmd.error = None;
        }
        if let Some(error) = &cmd.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if let Some(state) = &cmd.section {
            if let Some(error) = state.error {
                ui.colored_label(ui.visuals().error_fg_color, placement::support_error(lang, error));
            } else if state.draft.is_some() {
                ui.label(lang.t("drawing-section-place", "Click to place · Esc to cancel"));
            }
        }
        self.view.creation = Some(cmd);
    }

    pub(super) fn arrow_projection(&mut self, ui: &mut egui::Ui) {
        if !self.preview_ready()
            || self.view.dimension.is_some()
            || self.view.placement.is_some()
            || self.rename.is_some()
            || ui.ctx().text_edit_focused()
            || self.selection().is_none()
        {
            return;
        }
        let side = [
            (egui::Key::ArrowUp, Side::Above),
            (egui::Key::ArrowDown, Side::Below),
            (egui::Key::ArrowLeft, Side::Left),
            (egui::Key::ArrowRight, Side::Right),
        ]
        .into_iter()
        .find_map(|(key, side)| ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, key)).then_some(side));
        let Some(side) = side else { return };
        match self.place_arrow_projection(side) {
            Ok(true) => self.cancel_command(),
            Ok(false) => {}
            Err(error) => self.error = Some(error),
        }
    }

    fn place_arrow_projection(&mut self, side: Side) -> Result<bool, String> {
        let Some((page_index, key)) = self.selection() else { return Ok(false) };
        let page = self.pages().get(page_index).ok_or("missing drawing page")?;
        let doc = self.doc().ok_or("missing drawing")?;
        let sheet_index = doc.sheets().iter().position(|sheet| sheet["name"] == page.name).ok_or("missing drawing sheet")?;
        let view = doc.projected_view(sheet_index, page, key, side)?;
        self.session_edit(|session| session.add_view(sheet_index, view, None))?;
        Ok(true)
    }

    pub(super) fn section_panel(&mut self, ui: &mut egui::Ui, lang: &I18n, sources: &mut impl FnMut() -> OpenModels) {
        if self.view.creation.is_some() || self.view.dimension.is_some() {
            return;
        }
        let Some((page, view)) = self.selected_view() else { return };
        let Some(section) = view.section.clone() else { return };
        let page_name = page.name.clone();
        let lost = page.lost_supports.get(&view.key()).copied();
        let mut new_direction = None;
        let mut new_offset = None;
        let mut new_kind = None;
        let mut new_half_side = None;
        let mut new_letter = None;
        let offset_key = (page_name.clone(), view.key(), section_offset_bits(section.offset));
        let stored =
            self.view.section_offset.as_ref().filter(|(name, key, bits, _)| name == &offset_key.0 && *key == offset_key.1 && *bits == offset_key.2);
        let mut offset_text = stored.map_or_else(|| format!("{}", section.offset), |(_, _, _, text)| text.clone());
        let letter_key = (page_name.clone(), view.key(), section.letter.clone());
        let stored_letter = self
            .view
            .section_letter
            .as_ref()
            .filter(|(name, key, letter, _)| name == &letter_key.0 && *key == letter_key.1 && letter == &letter_key.2);
        let mut letter_text = stored_letter.map_or_else(|| section.letter.clone().unwrap_or_default(), |(_, _, _, text)| text.clone());
        let mut invalid_offset = false;
        egui::CollapsingHeader::new(lang.t("drawing-section-title", "Section contours")).default_open(true).show(ui, |ui| {
            if let Some(reason) = lost {
                ui.colored_label(ui.visuals().error_fg_color, placement::support_error(lang, reason));
            }
            if let Some(parent) = view.parent {
                ui.label(format!("{} {}", lang.t("drawing-view-parent", "parent"), dimensions::view_label(lang, parent)));
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.t("drawing-section-side", "View from"));
                for (direction, key, text) in [
                    (ProjectionDirection::Top, "drawing-section-from-plus-z", "From +Z"),
                    (ProjectionDirection::Bottom, "drawing-section-from-minus-z", "From −Z"),
                ] {
                    if ui.selectable_label(view.direction == direction, lang.t(key, text)).clicked() && view.direction != direction {
                        new_direction = Some(direction);
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.t("drawing-section-kind", "Mode"));
                for (kind, label) in [
                    (SectionKind::Full, lang.t("drawing-section-kind-full", "Full section")),
                    (SectionKind::Removed, lang.t("drawing-section-kind-removed", "Removed section")),
                    (SectionKind::Superimposed, lang.t("drawing-section-kind-superimposed", "Superimposed section")),
                    (SectionKind::HalfView, lang.t("drawing-section-kind-half-view", "Half view / section")),
                ] {
                    if ui.selectable_label(section.kind == kind, label).clicked() && section.kind != kind {
                        new_kind = Some(kind);
                    }
                }
            });
            if section.kind == SectionKind::HalfView {
                ui.horizontal_wrapped(|ui| {
                    ui.label(lang.t("drawing-section-half-side", "Cut half"));
                    for (side, label) in [
                        (HalfSectionSide::Right, lang.t("drawing-section-half-right", "Right / bottom")),
                        (HalfSectionSide::Left, lang.t("drawing-section-half-left", "Left / top")),
                    ] {
                        if ui.selectable_label(section.half_side == side, label).clicked() && section.half_side != side {
                            new_half_side = Some(side);
                        }
                    }
                });
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.t("drawing-section-offset", "Offset, mm"));
                let response = ui.add(egui::TextEdit::singleline(&mut offset_text).id_salt("drawing-section-offset").desired_width(72.0));
                let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let apply = ui.button(lang.t("drawing-section-offset-apply", "Apply")).clicked();
                if enter || apply {
                    match offset_text.trim().parse::<f64>() {
                        Ok(value) if value.is_finite() => new_offset = Some(value),
                        _ => invalid_offset = true,
                    }
                }
            });
            if invalid_offset {
                ui.colored_label(ui.visuals().error_fg_color, placement::support_error(lang, SupportError::InvalidOffset));
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.t("drawing-section-letter", "Section letter"));
                let response = ui.add(egui::TextEdit::singleline(&mut letter_text).id_salt("drawing-section-letter").desired_width(72.0));
                let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let apply = ui.button(lang.t("drawing-section-letter-apply", "Apply letter")).clicked();
                if enter || apply {
                    new_letter = Some(letter_text.trim().to_owned());
                }
            });
        });
        self.view.section_offset = Some((offset_key.0.clone(), offset_key.1, offset_key.2, offset_text));
        self.view.section_letter = Some((letter_key.0.clone(), letter_key.1, letter_key.2.clone(), letter_text));
        if new_direction.is_none() && new_offset.is_none() && new_kind.is_none() && new_half_side.is_none() && new_letter.is_none() {
            return;
        }
        if new_direction.is_some() || new_offset.is_some() || new_kind.is_some() || new_half_side.is_some() {
            let direction = new_direction.unwrap_or(view.direction);
            let mut updated = section;
            if let Some(offset) = new_offset {
                updated.offset = offset;
            }
            if let Some(kind) = new_kind {
                updated.kind = kind;
            }
            if let Some(side) = new_half_side {
                updated.half_side = side;
            }
            if self.update_section_view(&page_name, &view, &updated, direction, lang, sources).is_err() {
                return;
            }
            self.view.section_offset = None;
        }
        if let Some(letter) = new_letter {
            let result = self.rename_section_view(&page_name, &view, &letter, lang, sources);
            if result.is_ok() {
                self.view.section_letter = None;
            }
        }
    }

    fn rename_section_view(
        &mut self,
        page_name: &str,
        view: &mcadr_model::drawing::DrawingView,
        letter: &str,
        lang: &I18n,
        sources: &mut impl FnMut() -> OpenModels,
    ) -> Result<(), String> {
        let index = self
            .doc()
            .and_then(|doc| doc.sheets().iter().position(|sheet| sheet["name"].as_str() == Some(page_name)))
            .ok_or("missing drawing sheet")?;
        let models = sources();
        let cache = Arc::clone(&self.preview);
        let result = self.session_edit(|session| {
            let mut preview = cache.lock().unwrap_or_else(|error| error.into_inner());
            session.rename_section(index, view.key(), letter, &mut preview, &|path| models.lookup(path))
        });
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let message = if error.contains("do not fit on the sheet") {
                    lang.t("drawing-section-fit", "Section contours do not fit on the sheet or overlap another view.").to_owned()
                } else {
                    error
                };
                self.error = Some(message.clone());
                Err(message)
            }
        }
    }

    fn update_section_view(
        &mut self,
        page_name: &str,
        view: &mcadr_model::drawing::DrawingView,
        section: &mcadr_model::drawing::SectionView,
        direction: ProjectionDirection,
        lang: &I18n,
        sources: &mut impl FnMut() -> OpenModels,
    ) -> Result<(), String> {
        let prepared = (|| {
            let page = self.pages().iter().find(|page| page.name == page_name).ok_or(SupportError::MissingParent)?;
            let parent_key = view.parent.ok_or(SupportError::MissingParent)?;
            let parent = page.views.iter().find(|candidate| candidate.key() == parent_key).ok_or(SupportError::MissingParent)?;
            let preview = page.prepare_section(parent, section, direction)?;
            let mut candidate = view.clone();
            candidate.section = Some(section.clone());
            candidate.direction = direction;
            Ok::<_, SupportError>((preview, candidate))
        })();
        let (preview, candidate) = match prepared {
            Ok(value) => value,
            Err(reason) => {
                let message = placement::support_error(lang, reason).to_owned();
                self.error = Some(message.clone());
                return Err(message);
            }
        };
        let fits = self.pages().iter().find(|page| page.name == page_name).is_some_and(|page| preview.fits_placement(page, &candidate));
        if !fits {
            let message = lang.t("drawing-section-fit", "Section contours do not fit on the sheet or overlap another view.").to_owned();
            self.error = Some(message.clone());
            return Err(message);
        }
        let index = self
            .doc()
            .and_then(|doc| doc.sheets().iter().position(|sheet| sheet["name"].as_str() == Some(page_name)))
            .ok_or("missing drawing sheet")?;
        let models = sources();
        let cache = Arc::clone(&self.preview);
        let result = self.session_edit(|session| {
            let mut preview = cache.lock().unwrap_or_else(|error| error.into_inner());
            session.update_section(index, view.key(), direction, section.clone(), &mut preview, &|path| models.lookup(path))
        });
        if result.is_ok() {
            self.view.section_offset = None;
        }
        result
    }

    pub(super) fn commit_view(&mut self, view: View, lookup: &Lookup<'_>) -> Result<(), String> {
        let Some(cmd) = self.view.creation.as_ref() else { return Err("missing command".into()) };
        if let Some(state) = &cmd.section {
            let draft = state.draft.as_ref().ok_or("missing preview")?;
            let sheet = draft.sheet.clone();
            let index = self.doc().and_then(|doc| doc.sheets().iter().position(|s| s["name"] == sheet)).ok_or("missing sheet")?;
            let page = self.pages().iter().position(|p| p.name == sheet).ok_or("missing sheet")?;
            let key = view.key();
            let cache = Arc::clone(&self.preview);
            self.session_edit(|session| {
                let mut preview = cache.lock().unwrap_or_else(|error| error.into_inner());
                session.add_section_view(index, view.clone(), &mut preview, lookup)
            })?;
            self.view.selected_edge = None;
            self.view.creation = None;
            self.view.selected_view = Some((page, key));
            return Ok(());
        }
        let derived = cmd.source.is_none();
        let Draft { sheet, source, .. } = cmd.draft.as_ref().ok_or("missing preview")?;
        let (sheet, source) = (sheet.clone(), source.clone());
        let index = self.doc().and_then(|doc| doc.sheets().iter().position(|s| s["name"] == sheet)).ok_or("missing sheet")?;
        let page = self.pages().iter().position(|p| p.name == sheet).ok_or("missing sheet")?;
        let key = view.key();
        let parent = view.parent;
        self.session_edit(|session| session.add_view(index, view, source.as_ref()))?;
        self.view.selected_edge = None;
        if derived {
            if let Some(parent) = parent {
                self.view.selected_view = Some((page, parent));
            }
        } else {
            self.view.creation = None;
            self.view.selected_view = Some((page, key));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    fn place(drawing: &mut Standalone, ctx: &egui::Context, at: [f64; 2]) -> View {
        let fonts = drawing.current().unwrap().preview.fonts.clone();
        let cmd = drawing.view.creation.as_ref().unwrap();
        let page = &drawing.pages()[drawing.selected_sheet()];
        let mut placed = None;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let screen = |[x, y]: [f64; 2]| egui::pos2(x as f32, y as f32);
            assert!(cmd.show(page, ui.painter(), &fonts, &BTreeMap::new(), screen, [1., 1.], 1.0).is_none());
            placed = cmd.show(page, ui.painter(), &fonts, &BTreeMap::new(), screen, at, 1.0);
        });
        output.textures_delta.clear();
        let view = placed.unwrap();
        drawing.commit_view(view.clone(), &|_| None).unwrap();
        drawing.start_render(ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        view
    }

    #[test]
    fn standalone_views_empty_sheet_click_and_cancel_3d() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings");
        let mut drawing = Standalone::open(root.join("standalone.drawing.json"), egui::Context::default(), OpenModels::default());
        drawing.wait_preview();
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 800.]).build_ui_state(
            |ui, d: &mut Standalone| {
                ui.horizontal(|ui| d.toolbar(ui, &lang));
                if !d.picking_direction() {
                    d.show(ui, &BTreeMap::new(), &lang, |_| Some(root.join("variants/b.json")), OpenModels::default);
                }
            },
            drawing,
        );
        h.run();
        for cancel in [true, false] {
            h.get_by_label("Create view").click();
            h.run();
            h.get_by_label("Choose model…").click();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while h.query_by_label("Direction from 3D").is_none() {
                assert!(std::time::Instant::now() < deadline, "source did not load");
                h.step();
                std::thread::yield_now();
            }
            h.run();
            if cancel {
                h.get_by_label("Direction from 3D").click();
                h.run();
                assert!(h.state().picking_direction());
                h.key_press(egui::Key::Escape);
                h.run();
                assert!(!h.state().picking_direction());
                assert!(!h.state().can_undo());
            }
        }
        let pos = egui::pos2(600., 360.);
        h.hover_at(pos);
        h.run();
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE });
            h.step();
        }
        h.run();
        let mut drawing = h.into_state();
        drawing.wait_preview();
        assert!(drawing.can_undo(), "{:?}", drawing.error_text());
        assert_eq!(drawing.pages()[0].views.len(), 1);
        assert_eq!(drawing.selection(), Some((0, DimensionView::Instance(1))));
        assert_eq!(drawing.doc().unwrap().view_source(0, DimensionView::Instance(1)).unwrap().unwrap().document, Path::new("variants/b.json"));
    }

    #[test]
    fn standalone_views_from_model_place_undo_save_and_reopen() {
        let dir = std::env::temp_dir().join(format!("datum-place-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        let original = include_str!("../../../../tests/drawings/variants/b.json");
        std::fs::write(&model, original).unwrap();
        let path = dir.join("sheet.drawing.json");
        DrawingSession::new_from_model(&path, &model).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1450., 500.]).build_ui_state(
            |ui, d: &mut Standalone| {
                ui.horizontal(|ui| d.toolbar(ui, &lang));
                d.creation_panel(ui, &lang, |_| None, &mut OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.get_by_label("Create view").click();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while h.query_by_label("Direction from 3D").is_none() {
            assert!(std::time::Instant::now() < deadline, "source did not load");
            h.step();
            std::thread::yield_now();
        }
        h.run();
        assert!(!h.state().can_undo());
        h.get_by_label("Direction from 3D").click();
        h.run();
        assert!(h.state().picking_direction());
        assert!(h.state_mut().cube_direction([1, 1, 1]));
        assert!(!h.state().picking_direction());
        h.run();
        assert!(matches!(h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap().view.direction, ProjectionDirection::Inclined { .. }));
        h.get_by_label("FRONT").click();
        h.run();
        let front = place(h.state_mut(), &ctx, [100., 200.]);
        assert_eq!(front.direction, ProjectionDirection::Front);
        h.run();
        h.get_by_label("Projected view").click();
        h.run();
        h.get_by_label("TOP").click();
        h.run();
        let top = place(h.state_mut(), &ctx, [140., 110.]);
        assert_eq!(top.parent, Some(front.key()));
        assert_eq!(front.origin[0], top.origin[0]);
        let mut drawing = h.into_state();
        drawing.undo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().len(), 1);
        drawing.undo().unwrap();
        assert!(!drawing.is_modified());
        assert_eq!(drawing.doc().unwrap().source(), Some(Path::new("part.json")));
        drawing.redo().unwrap();
        drawing.redo().unwrap();
        drawing.save().unwrap();
        let doc = DrawingDocument::open(&path).unwrap();
        let preview = DrawingPreview::default().render(&doc).unwrap();
        let top_key = top.key();
        assert_eq!(preview.pages[0].views, [front, top]);
        assert_eq!(doc.view_source(0, top_key).unwrap().unwrap().document, Path::new("part.json"));
        assert_eq!(std::fs::read_to_string(model).unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn paper_rect(h: &egui_kittest::Harness<'_, Standalone>, index: usize) -> Rect {
        let mut papers: Vec<Rect> = h
            .output()
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect)
                    if rect.fill == egui::Color32::WHITE && rect.stroke.color == egui::Color32::from_gray(128) && rect.rect.width() > 100. =>
                {
                    Some(rect.rect)
                }
                _ => None,
            })
            .collect();
        papers.sort_by(|a, b| a.left().total_cmp(&b.left()));
        papers.get(index).copied().unwrap_or_else(|| panic!("sheet paper {index} was not drawn"))
    }

    fn sheet_screen(paper: Rect, size: [f64; 2], [x, y]: [f64; 2]) -> egui::Pos2 {
        egui::pos2(paper.left() + (x / size[0]) as f32 * paper.width(), paper.bottom() - (y / size[1]) as f32 * paper.height())
    }

    fn screen_on(h: &egui_kittest::Harness<'_, Standalone>, index: usize, size: [f64; 2], local: [f64; 2]) -> egui::Pos2 {
        sheet_screen(paper_rect(h, index), size, local)
    }

    fn sheet_local(paper: Rect, size: [f64; 2], at: egui::Pos2) -> [f64; 2] {
        [f64::from((at.x - paper.left()) / paper.width()) * size[0], f64::from((paper.bottom() - at.y) / paper.height()) * size[1]]
    }

    fn color_segments(h: &egui_kittest::Harness<'_, Standalone>, color: egui::Color32) -> Vec<[egui::Pos2; 2]> {
        fn collect(shape: &egui::Shape, color: egui::Color32, out: &mut Vec<[egui::Pos2; 2]>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, color, out)),
                egui::Shape::LineSegment { points, stroke } if stroke.color == color => out.push(*points),
                egui::Shape::Path(path) => {
                    if let egui::epaint::ColorMode::Solid(stroke_color) = &path.stroke.color
                        && *stroke_color == color
                    {
                        for pair in path.points.windows(2) {
                            out.push([pair[0], pair[1]]);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &h.output().shapes {
            collect(&clipped.shape, color, &mut out);
        }
        out
    }

    fn preview_segments_of(h: &egui_kittest::Harness<'_, Standalone>, valid: bool) -> Vec<[egui::Pos2; 2]> {
        color_segments(h, placement::preview_stroke(valid).color)
    }

    fn preview_segments(h: &egui_kittest::Harness<'_, Standalone>) -> Vec<[egui::Pos2; 2]> {
        preview_segments_of(h, true)
    }

    fn screen_texts(h: &egui_kittest::Harness<'_, Standalone>) -> Vec<(String, egui::Pos2)> {
        fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, out)),
                egui::Shape::Text(text) => out.push((text.galley.text().to_owned(), text.pos)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &h.output().shapes {
            collect(&clipped.shape, &mut out);
        }
        out
    }

    fn screen_polygons(h: &egui_kittest::Harness<'_, Standalone>) -> Vec<Vec<egui::Pos2>> {
        fn collect(shape: &egui::Shape, out: &mut Vec<Vec<egui::Pos2>>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, out)),
                egui::Shape::Path(path) if path.fill != egui::Color32::TRANSPARENT => out.push(path.points.clone()),
                egui::Shape::Mesh(mesh) => out.push(mesh.vertices.iter().map(|vertex| vertex.pos).collect()),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &h.output().shapes {
            collect(&clipped.shape, &mut out);
        }
        out
    }

    fn mark_lines(mark: &mcadr_model::drawing::SectionMarkGeometry) -> Vec<[[f64; 2]; 2]> {
        mark.strokes
            .iter()
            .filter_map(|stroke| match stroke.geometry {
                Geometry::Line { from, to } => Some([from, to]),
                _ => None,
            })
            .collect()
    }

    fn layer_color(page: &DrawingPage, element: mcadr_drawing::sheet::DrawingElement) -> egui::Color32 {
        let [r, g, b] = page.sheet.color(element);
        egui::Color32::from_rgb(r, g, b)
    }

    fn assert_mark_on_screen(
        h: &egui_kittest::Harness<'_, Standalone>,
        index: usize,
        page: &DrawingPage,
        mark: &mcadr_model::drawing::SectionMarkGeometry,
    ) {
        let close = |a: egui::Pos2, b: egui::Pos2| (a.x - b.x).abs() < 1.0 && (a.y - b.y).abs() < 1.0;
        let size = page.sheet.size_mm;
        let paper = paper_rect(h, index);
        let segments = color_segments(h, layer_color(page, mcadr_drawing::sheet::DrawingElement::Contour));
        let polygons = screen_polygons(h);
        for stroke in &mark.strokes {
            match stroke.geometry {
                Geometry::Line { from, to } => {
                    let a = sheet_screen(paper, size, from);
                    let b = sheet_screen(paper, size, to);
                    assert!(
                        segments.iter().any(|[p, q]| (close(*p, a) && close(*q, b)) || (close(*p, b) && close(*q, a))),
                        "section mark line {from:?}->{to:?} is missing on screen"
                    );
                }
                Geometry::Triangle { points } => {
                    let expected = points.map(|point| sheet_screen(paper, size, point));
                    assert!(
                        polygons.iter().any(|polygon| expected.iter().all(|point| polygon.iter().any(|vertex| close(*vertex, *point)))),
                        "section mark arrow {points:?} is missing on screen"
                    );
                }
                Geometry::Arc { .. } => panic!("section marks have no arcs"),
            }
        }
        let texts = screen_texts(h);
        let mut expected = BTreeMap::<&str, usize>::new();
        for text in &mark.texts {
            *expected.entry(text.text.as_str()).or_default() += 1;
        }
        for (text, count) in expected {
            let drawn = texts.iter().filter(|(drawn, _)| drawn == text).count();
            assert!(drawn >= count, "section mark text `{text}` is missing on screen: {texts:?}");
        }
    }

    fn draft_placed(drawing: &Standalone, at: [f64; 2]) -> View {
        let fonts = drawing.current().unwrap().preview.fonts.clone();
        let cmd = drawing.view.creation.as_ref().unwrap();
        let page = &drawing.pages()[drawing.selected_sheet()];
        let ctx = egui::Context::default();
        let mut placed = None;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let screen = |[x, y]: [f64; 2]| egui::pos2(x as f32, y as f32);
            placed = cmd.show(page, ui.painter(), &fonts, &BTreeMap::new(), screen, at, 1.0);
        });
        output.textures_delta.clear();
        placed.expect("the draft section must be placeable at the cursor")
    }

    fn preview_local_bounds(h: &egui_kittest::Harness<'_, Standalone>, index: usize, size: [f64; 2]) -> ([f64; 2], [f64; 2]) {
        let segments = preview_segments(h);
        assert!(!segments.is_empty(), "no visible preview lines");
        let paper = paper_rect(h, index);
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for [from, to] in segments {
            for point in [from, to] {
                let local = sheet_local(paper, size, point);
                for (i, value) in local.into_iter().enumerate() {
                    min[i] = min[i].min(value);
                    max[i] = max[i].max(value);
                }
            }
        }
        (min, max)
    }

    fn click_at(h: &mut egui_kittest::Harness<'_, Standalone>, pos: egui::Pos2) {
        h.hover_at(pos);
        h.run();
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE });
            h.step();
        }
        h.run();
    }

    fn hover_at(h: &mut egui_kittest::Harness<'_, Standalone>, pos: egui::Pos2) {
        h.hover_at(pos);
        h.run();
    }

    fn wait_ready(h: &mut egui_kittest::Harness<'_, Standalone>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            h.step();
            if h.state().preview_ready() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "preview did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        h.run();
    }

    fn flange_section_drawing(name: &str, views: serde_json::Value) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("datum-section-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings");
        std::fs::copy(root.join("flange-drill.json"), dir.join("flange-drill.json")).unwrap();
        let doc = serde_json::json!({
            "format":"datum-drawing/1",
            "source":"flange-drill.json",
            "sheets":[{
                "name":"drawing","op":"drawing_sheet","inputs":["drill"],"standard":"ESKD","format":"A4","orientation":"landscape",
                "metadata":{VIEWS_KEY:views}
            }]
        });
        let path = dir.join(format!("{name}.drawing.json"));
        std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        path
    }

    #[test]
    fn standalone_section_contours_create_along_axis_and_two_supports() {
        use mcadr_model::drawing::dimensions::AnchorKind;

        let path = flange_section_drawing(
            "create",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[60.,120.],"scale":2.}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        drawing.select_view(0, DimensionView::Instance(1));
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.query_all_by_label("Section contours").next().unwrap().click();
        h.run();
        assert!(h.state().view.creation.as_ref().is_some_and(|cmd| cmd.section.is_some()));
        assert!(
            h.query_by_label("Section contours, visible edges behind the plane and hatching are shown. The section mark А–А and arrows are not shown in the PDF yet.")
                .is_none(),
            "the old limitation warning must be gone"
        );
        assert!(h.query_all_by_label("Offset, mm").next().is_some());
        assert!(h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.is_some());
        h.get_by_label("From −Z").click();
        h.run();
        let draft = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.as_ref().unwrap().view.clone();
        assert_eq!(draft.direction, ProjectionDirection::Bottom);
        assert_eq!(draft.section.as_ref().unwrap().supports, SectionSupports::Axis);
        assert_eq!(draft.side, Some(Side::Above));
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let paper = paper_rect(&h, 0);
        let at = sheet_screen(paper, sheet_size, [200., 100.]);
        hover_at(&mut h, at);
        assert!(!preview_segments(&h).is_empty(), "section contours must show a valid preview");
        let page = &h.state().pages()[0];
        let draft_state = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.as_ref().unwrap();
        let mut placed = draft_state.view.clone();
        draft_state.preview.center_on(&mut placed, sheet_local(paper, sheet_size, at));
        let regions = draft_state.preview.hatch_regions(&placed);
        let masks = nominal_text_masks(page.sheet.texts.iter());
        let expected_hatch: Vec<_> = hatch_regions(&regions, &page.hatch, &masks)
            .into_iter()
            .filter_map(|geometry| match geometry {
                Geometry::Line { from, to } => Some([from, to]),
                _ => None,
            })
            .collect();
        assert!(expected_hatch.len() > 5, "the draft section must hatch");
        let segments = preview_segments(&h);
        let close = |a: egui::Pos2, b: egui::Pos2| (a.x - b.x).abs() < 1.5 && (a.y - b.y).abs() < 1.5;
        for [from, to] in &expected_hatch {
            let a = sheet_screen(paper, sheet_size, *from);
            let b = sheet_screen(paper, sheet_size, *to);
            assert!(
                segments.iter().any(|[p, q]| (close(*p, a) && close(*q, b)) || (close(*p, b) && close(*q, a))),
                "draft preview is missing hatch line {from:?}->{to:?}"
            );
        }
        click_at(&mut h, at);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.is_section()).expect("placed section").clone();
        assert_eq!(section.id, Some(2));
        assert_eq!(section.parent, Some(DimensionView::Instance(1)));
        assert_eq!(section.direction, ProjectionDirection::Bottom);
        assert_eq!(
            section.section,
            Some(SectionView {
                supports: SectionSupports::Axis,
                offset: 0.0,
                letter: Some("А".into()),
                kind: SectionKind::Full,
                rotation_deg: 0.0,
                half_side: HalfSectionSide::Right,
            })
        );
        assert_eq!(section.side, Some(Side::Above));
        assert!(section.detached, "a click below the parent for a Bottom section is freely placed");
        assert!(page.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"), "a free section shows its designation");
        assert!(!page.section_mark_geometry(&section).unwrap().strokes.is_empty());
        assert!(page.section_preview(&section).is_some());
        assert!(page.view_projection(&section).is_none());
        let expected: Vec<_> = page.section_preview(&section).unwrap().view_lines(&section).collect();
        assert!(!expected.is_empty());
        assert!(expected.iter().all(|[from, to]| page.strokes.iter().any(|stroke| {
            matches!(stroke.geometry, Geometry::Line { from: f, to: t } if f == *from && t == *to)
                || matches!(stroke.geometry, Geometry::Line { from: f, to: t } if f == *to && t == *from)
        })));
        let fonts = DrawingPreview::default().render(h.state().doc().unwrap()).unwrap().fonts;
        let contour_pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        assert!(!contour_pdf.is_empty());
        assert!(h.state().can_undo());

        // A second section contour traced by two opposite hole centres stays independent.
        h.state_mut().select_view(0, DimensionView::Instance(1));
        h.run();
        h.query_all_by_label("Section contours").next().unwrap().click();
        h.run();
        h.get_by_label("Two supports").click();
        h.run();
        assert!(h.query_by_label("Click the first support on the parent view · Esc to cancel").is_some());
        let page = &h.state().pages()[0];
        let geometry = &page.dimension_views[&DimensionView::Instance(1)];
        let mut centres: Vec<[f64; 2]> = geometry
            .targets(LinearDirection::Horizontal)
            .filter(|(_, kind, _)| *kind == AnchorKind::Center)
            .map(|(_, _, positions)| positions[0])
            .collect();
        centres.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
        let first = centres.first().copied().unwrap();
        let last = centres.iter().rev().find(|point| point[0] != first[0]).copied().unwrap();
        assert_eq!(first[1], last[1]);
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        click_at(&mut h, sheet_screen(paper, sheet_size, first));
        assert_eq!(h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().anchors.len(), 1);
        assert!(h.query_by_label("Click the second support on the same horizontal line").is_some());
        click_at(&mut h, sheet_screen(paper, sheet_size, last));
        h.run();
        let state = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap();
        assert_eq!(state.anchors.len(), 2);
        assert!(state.draft.is_some(), "anchors must prepare a preview: {:?}", state.error);
        let at = sheet_screen(paper, sheet_size, [250., 65.]);
        click_at(&mut h, at);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        assert_eq!(page.views.len(), 3);
        let sections: Vec<_> = page.views.iter().filter(|view| view.is_section()).cloned().collect();
        assert_eq!(sections.len(), 2);
        assert_ne!(sections[0].key(), sections[1].key());
        assert_eq!(sections[1].section.as_ref().unwrap().letter.as_deref(), Some("Б"));
        assert_eq!(sections[1].side, Some(Side::Below));
        assert!(!sections[1].detached, "a click below the parent for a Top section attaches it");
        assert!(matches!(sections[1].section.as_ref().unwrap().supports, SectionSupports::Anchors { .. }));
        assert!(sections.iter().all(|section| page.view_projection(section).is_none() && page.section_preview(section).is_some()));
        let first_lines: Vec<_> = page.section_preview(&sections[0]).unwrap().view_lines(&sections[0]).collect();
        let second_lines: Vec<_> = page.section_preview(&sections[1]).unwrap().view_lines(&sections[1]).collect();
        assert_ne!(first_lines, second_lines);

        // A tangent offset in the creation panel reports the reason and changes neither the document nor history.
        h.state_mut().select_view(0, DimensionView::Instance(1));
        h.run();
        let views_before = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].clone();
        let can_undo = h.state().can_undo();
        h.query_all_by_label("Section contours").next().unwrap().click();
        h.run();
        let rect = h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().rect();
        click_at(&mut h, rect.center());
        h.key_press(egui::Key::Backspace);
        h.run();
        h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().type_text("5");
        h.run();
        h.get_by_label("Apply").click();
        h.run();
        assert!(h.query_all_by_label("The cutting plane touches the body. Move the offset away from faces.").next().is_some());
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], views_before);
        assert_eq!(h.state().can_undo(), can_undo);
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().view.creation.is_none());
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], views_before);
        assert_eq!(h.state().can_undo(), can_undo);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_section_contours_edit_side_offset_move_scale_save() {
        use mcadr_model::drawing::dimensions::AnchorKind;

        let path = flange_section_drawing(
            "edit",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[60.,120.],"scale":2.}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        // Create a section contour by two supports at offset 0.
        drawing.select_view(0, DimensionView::Instance(1));
        drawing.view.creation = Some(Command::new_section());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.get_by_label("Two supports").click();
        h.run();
        let page = &h.state().pages()[0];
        let geometry = &page.dimension_views[&DimensionView::Instance(1)];
        let mut centres: Vec<[f64; 2]> = geometry
            .targets(LinearDirection::Horizontal)
            .filter(|(_, kind, _)| *kind == AnchorKind::Center)
            .map(|(_, _, positions)| positions[0])
            .collect();
        centres.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
        let first = centres.first().copied().unwrap();
        let last = centres.iter().rev().find(|point| point[0] != first[0]).copied().unwrap();
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        click_at(&mut h, sheet_screen(paper, sheet_size, first));
        click_at(&mut h, sheet_screen(paper, sheet_size, last));
        h.run();
        click_at(&mut h, sheet_screen(paper, sheet_size, [200., 180.]));
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.is_section()).expect("placed section").clone();
        let key = section.key();
        let supports = section.section.as_ref().unwrap().supports.clone();
        let top_lines: Vec<_> = page.section_preview(&section).unwrap().view_lines(&section).collect();
        assert!(h.state().selection().is_some());

        // Panel side toggle after placement.
        assert!(h.query_all_by_label("Section contours").next().is_some());
        h.get_by_label("From −Z").click();
        h.run();
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let bottom = page.views.iter().find(|view| view.key() == key).unwrap().clone();
        assert_eq!(bottom.direction, ProjectionDirection::Bottom);
        assert_eq!(bottom.section.as_ref().unwrap().supports, supports);
        assert_eq!(bottom.section.as_ref().unwrap().offset, 0.0);
        let bottom_lines: Vec<_> = page.section_preview(&bottom).unwrap().view_lines(&bottom).collect();
        assert_ne!(bottom_lines, top_lines);
        assert!(h.state().can_undo());
        h.state_mut().undo().unwrap();
        h.run();
        wait_ready(&mut h);
        assert_eq!(h.state().pages()[0].views.iter().find(|view| view.key() == key).unwrap().direction, ProjectionDirection::Top);
        h.state_mut().redo().unwrap();
        h.run();
        wait_ready(&mut h);
        assert_eq!(h.state().pages()[0].views.iter().find(|view| view.key() == key).unwrap().direction, ProjectionDirection::Bottom);
        h.state_mut().undo().unwrap();
        h.run();
        wait_ready(&mut h);
        h.state_mut().select_view(0, key);
        h.run();

        // Invalid offset reports the tangent diagnostic without touching the document or history.
        let before = h.state().doc().unwrap().sheets().to_vec();
        let can_undo = h.state().can_undo();
        let rect = h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().rect();
        click_at(&mut h, rect.center());
        h.key_press(egui::Key::Backspace);
        h.run();
        h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().type_text("5");
        h.run();
        h.get_by_label("Apply").click();
        h.run();
        assert!(h.query_by_label("The cutting plane touches the body. Move the offset away from faces.").is_some());
        assert_eq!(h.state().doc().unwrap().sheets(), before.as_slice());
        assert_eq!(h.state().can_undo(), can_undo);

        // Offset 3 succeeds as one undo step and changes the contours.
        let rect = h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().rect();
        click_at(&mut h, rect.center());
        h.key_press(egui::Key::Backspace);
        h.run();
        h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().type_text("3");
        h.run();
        h.get_by_label("Apply").click();
        h.run();
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let shifted = page.views.iter().find(|view| view.key() == key).unwrap().clone();
        assert_eq!(shifted.section.as_ref().unwrap().offset, 3.0);
        let shifted_lines: Vec<_> = page.section_preview(&shifted).unwrap().view_lines(&shifted).collect();
        assert_ne!(shifted_lines, bottom_lines);
        h.state_mut().undo().unwrap();
        h.run();
        wait_ready(&mut h);
        assert_eq!(h.state().pages()[0].views.iter().find(|view| view.key() == key).unwrap().section.as_ref().unwrap().offset, 0.0);
        h.state_mut().select_view(0, key);
        h.run();
        assert_eq!(h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().value().as_deref(), Some("0"));
        h.state_mut().redo().unwrap();
        h.run();
        wait_ready(&mut h);
        h.state_mut().select_view(0, key);
        h.run();
        assert_eq!(h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().value().as_deref(), Some("3"));
        h.state_mut().select_view(0, DimensionView::Instance(1));
        h.run();
        h.state_mut().select_view(0, key);
        h.run();
        assert_eq!(h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().value().as_deref(), Some("3"));

        // Moving and scaling the section preserve its supports, offset and plane.
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.key() == key).unwrap().clone();
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let center = page.view_center(&section).unwrap();
        let from = sheet_screen(paper, sheet_size, center);
        let to = sheet_screen(paper, sheet_size, [center[0] + 10., center[1] + 5.]);
        drag_between(&mut h, from, to);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let moved = page.views.iter().find(|view| view.key() == key).unwrap().clone();
        assert_ne!(moved.origin, section.origin);
        assert_eq!(moved.section, section.section);
        assert!(h.state().can_undo());
        h.state_mut().scale_selected_view(4.0).unwrap();
        h.run();
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let scaled = page.views.iter().find(|view| view.key() == key).unwrap().clone();
        assert_eq!(scaled.scale, 4.0);
        assert_eq!(scaled.section, section.section);
        let scaled_lines: Vec<_> = page.section_preview(&scaled).unwrap().view_lines(&scaled).collect();
        assert_eq!(scaled_lines.len(), shifted_lines.len());
        h.state_mut().undo().unwrap();
        h.run();
        wait_ready(&mut h);
        assert_eq!(h.state().pages()[0].views.iter().find(|view| view.key() == key).unwrap().scale, section.scale);

        // Saving and reopening restores the section and its contours.
        let mut drawing = h.into_state();
        drawing.save().unwrap();
        let reopened_doc = DrawingDocument::open(&path).unwrap();
        let rendered = DrawingPreview::default().render(&reopened_doc).unwrap();
        let page = &rendered.pages[0];
        let saved = page.views.iter().find(|view| view.key() == key).unwrap().clone();
        assert_eq!(saved.section, section.section);
        assert!(page.section_preview(&saved).is_some());
        let mut reopened = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        reopened.wait_preview();
        assert!(reopened.error_text().is_none(), "{:?}", reopened.error_text());
        reopened.select_view(0, key);
        let reopened_view = reopened.pages()[0].views.iter().find(|view| view.key() == key).unwrap().clone();
        assert!(reopened.pages()[0].section_preview(&reopened_view).is_some());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_section_panel_renames_letter_and_rejects_invalid_or_duplicate() {
        let path = flange_section_drawing(
            "rename-letter",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[60.,120.],"scale":2.},
                {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,80.],"scale":2.,
                 "section":{"supports":{"kind":"axis"},"offset":0.0,"letter":"А"}},
                {"direction":"top","id":3,"parent":{"instance":1},"origin":[170.,80.],"scale":2.,
                 "section":{"supports":{"kind":"axis"},"offset":0.0,"letter":"Б"}}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        drawing.select_view(0, DimensionView::Instance(2));
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.run();
        let initial_doc = h.state().doc().unwrap().sheets().to_vec();
        assert_eq!(h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().value().as_deref(), Some("А"));

        // Invalid letter: show the error and keep the typed text.
        let rect = h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().rect();
        click_at(&mut h, rect.center());
        h.key_press(egui::Key::Backspace);
        h.run();
        h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().type_text("Х");
        h.run();
        h.get_by_label("Apply letter").click();
        h.run();
        assert!(h.query_all_by_label_contains("invalid section letter").next().is_some(), "error must be shown");
        assert_eq!(h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().value().as_deref(), Some("Х"));
        assert_eq!(h.state().doc().unwrap().sheets(), initial_doc.as_slice());
        assert!(!h.state().can_undo());

        // Duplicate letter: rejected without losing the input.
        let rect = h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().rect();
        click_at(&mut h, rect.center());
        h.key_press(egui::Key::Backspace);
        h.run();
        h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().type_text("Б");
        h.run();
        h.get_by_label("Apply letter").click();
        h.run();
        assert!(h.query_all_by_label_contains("already used").next().is_some(), "duplicate error must be shown");
        assert_eq!(h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().value().as_deref(), Some("Б"));
        assert_eq!(h.state().doc().unwrap().sheets(), initial_doc.as_slice());
        assert!(!h.state().can_undo());

        // A free letter renames the label and both trace letters as one undo step.
        let rect = h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().rect();
        click_at(&mut h, rect.center());
        h.key_press(egui::Key::Backspace);
        h.run();
        h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().type_text("В");
        h.run();
        h.get_by_label("Apply letter").click();
        h.run();
        wait_ready(&mut h);
        h.run();
        h.run();
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        assert_eq!(section.section.as_ref().unwrap().letter.as_deref(), Some("В"));
        assert!(page.sheet.texts.iter().any(|text| text.text == "В\u{2014}В"));
        assert!(page.sheet.texts.iter().any(|text| text.text == "Б\u{2014}Б"));
        assert!(!page.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        let mark = page.section_mark_geometry(&section).unwrap();
        assert_eq!(mark.texts.iter().filter(|text| text.text == "В").count(), 2);
        assert!(!mark.texts.iter().any(|text| text.text == "А"));
        assert_eq!(h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().value().as_deref(), Some("В"));
        assert!(h.state().can_undo());

        // Undo restores the old letter and the field follows the rendered view.
        h.state_mut().undo().unwrap();
        h.run();
        wait_ready(&mut h);
        h.run();
        h.run();
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        assert_eq!(section.section.as_ref().unwrap().letter.as_deref(), Some("А"));
        assert!(page.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        assert!(!page.sheet.texts.iter().any(|text| text.text == "В\u{2014}В"));
        h.state_mut().select_view(0, DimensionView::Instance(2));
        h.run();
        assert_eq!(h.get_all_by_role(egui::accesskit::Role::TextInput).nth(1).unwrap().value().as_deref(), Some("А"));
        assert!(!h.state().can_undo());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_section_draft_designation_follows_rule_6_7_and_stays_out_of_pdf() {
        let path = flange_section_drawing(
            "draft-mark",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[60.,120.],"scale":2.}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        drawing.select_view(0, DimensionView::Instance(1));
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let baseline_page = &h.state().pages()[0];
        let baseline_strokes = baseline_page.strokes.len();
        let baseline_texts = baseline_page.sheet.texts.len();
        let fonts = DrawingPreview::default().render(h.state().doc().unwrap()).unwrap().fonts;
        let baseline_pdf =
            mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &baseline_page.sheet, strokes: &baseline_page.strokes }], &fonts).unwrap();

        h.query_all_by_label("Section contours").next().unwrap().click();
        h.run();
        let paper = paper_rect(&h, 0);

        // A Top section above the parent centre is freely placed: the full designation is drawn.
        hover_at(&mut h, sheet_screen(paper, sheet_size, [150., 190.]));
        let free = draft_placed(h.state(), [150., 190.]);
        assert_eq!(free.direction, ProjectionDirection::Top);
        assert_eq!(free.side, Some(Side::Below));
        assert!(free.detached, "above the parent centre a Top section is free");
        let page = &h.state().pages()[0];
        let draft = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.as_ref().unwrap();
        let free_mark = draft.preview.section_mark_geometry(page, &free).unwrap();
        assert_eq!((free_mark.strokes.len(), free_mark.texts.len()), (6, 3));
        assert_mark_on_screen(&h, 0, page, &free_mark);

        // Symmetric z=0 attached below the parent in direct relation omits the designation.
        hover_at(&mut h, sheet_screen(paper, sheet_size, [150., 80.]));
        let attached = draft_placed(h.state(), [150., 80.]);
        assert!(!attached.detached, "below the parent centre a Top section attaches");
        assert_eq!(attached.side, Some(Side::Below));
        assert_eq!(attached.origin[0], 60., "attached section shares the parent horizontal origin");
        let page = &h.state().pages()[0];
        let draft = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.as_ref().unwrap();
        let attached_mark = draft.preview.section_mark_geometry(page, &attached).unwrap();
        assert!(attached_mark.strokes.is_empty() && attached_mark.texts.is_empty() && attached_mark.bounds.is_none());
        let texts = screen_texts(&h);
        assert!(texts.iter().all(|(text, _)| text != "А\u{2014}А" && text != "А"), "omitted draft mark must not be drawn: {texts:?}");

        // Offset +3 breaks symmetry: the designation comes back even in direct relation.
        let rect = h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().rect();
        click_at(&mut h, rect.center());
        h.key_press(egui::Key::Backspace);
        h.run();
        h.get_all_by_role(egui::accesskit::Role::TextInput).next().unwrap().type_text("3");
        h.run();
        h.get_by_label("Apply").click();
        h.run();
        hover_at(&mut h, sheet_screen(paper, sheet_size, [150., 80.]));
        let offset = draft_placed(h.state(), [150., 80.]);
        assert!(!offset.detached);
        assert_eq!(offset.section.as_ref().unwrap().offset, 3.0);
        let page = &h.state().pages()[0];
        let draft = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.as_ref().unwrap();
        let offset_mark = draft.preview.section_mark_geometry(page, &offset).unwrap();
        assert_eq!((offset_mark.strokes.len(), offset_mark.texts.len()), (6, 3));
        assert_mark_on_screen(&h, 0, page, &offset_mark);

        // While the draft is not confirmed, page strokes, texts and the PDF stay unchanged.
        let page = &h.state().pages()[0];
        assert_eq!(page.strokes.len(), baseline_strokes);
        assert_eq!(page.sheet.texts.len(), baseline_texts);
        let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        assert_eq!(pdf, baseline_pdf);

        // Confirming the draft adds the designation to page output and the PDF.
        click_at(&mut h, sheet_screen(paper, sheet_size, [150., 80.]));
        wait_ready(&mut h);
        h.run();
        h.run();
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.is_section()).expect("placed section").clone();
        assert_eq!(section.section.as_ref().unwrap().letter.as_deref(), Some("А"));
        assert_eq!(section.section.as_ref().unwrap().offset, 3.0);
        assert_eq!(section.side, Some(Side::Below));
        assert!(!section.detached);
        assert_eq!(section.origin[0], 60.);
        let mark = page.section_mark_geometry(&section).unwrap();
        assert_eq!((mark.strokes.len(), mark.texts.len()), (6, 3));
        assert!(page.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        assert!(page.strokes.len() > baseline_strokes);
        assert!(page.sheet.texts.len() > baseline_texts);
        assert_mark_on_screen(&h, 0, page, &mark);
        let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        assert_ne!(pdf, baseline_pdf);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_section_placed_designation_is_shared_by_screen_and_pdf() {
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/flange-section.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(example, ctx, OpenModels::default());
        drawing.wait_preview();
        drawing.select_view(0, DimensionView::Instance(2));
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.run();
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        let mark = page.section_mark_geometry(&section).unwrap();
        assert_eq!((mark.strokes.len(), mark.texts.len()), (6, 3));
        for stroke in &mark.strokes {
            assert!(page.strokes.iter().any(|candidate| {
                candidate.width_mm == stroke.width_mm
                    && match (candidate.geometry, stroke.geometry) {
                        (Geometry::Line { from: a, to: b }, Geometry::Line { from: c, to: d }) => (a == c && b == d) || (a == d && b == c),
                        (Geometry::Triangle { points: a }, Geometry::Triangle { points: b }) => a == b,
                        _ => false,
                    }
            }));
        }
        for text in &mark.texts {
            assert!(page.sheet.texts.contains(text));
        }
        assert_mark_on_screen(&h, 0, page, &mark);
        let fonts = DrawingPreview::default().render(h.state().doc().unwrap()).unwrap().fonts;
        let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        assert!(pdf.starts_with(b"%PDF-") && pdf.len() > 1000);
        let trace_y = |mark: &mcadr_model::drawing::SectionMarkGeometry| {
            mark.strokes
                .iter()
                .find_map(|stroke| match stroke.geometry {
                    Geometry::Line { from, to } if from[1] == to[1] => Some(from[1]),
                    _ => None,
                })
                .expect("horizontal section line")
        };
        let old_y = trace_y(&mark);

        // The designation follows the parent transform and stays part of page output.
        h.state_mut()
            .session_edit(|session| {
                session.edit(|doc| {
                    let views = doc.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().ok_or("missing views")?;
                    let parent = views.iter_mut().find(|view| view.get("id") == Some(&serde_json::json!(1))).ok_or("missing parent")?;
                    parent["origin"] = serde_json::json!([70., 125.]);
                    parent["scale"] = serde_json::json!(4.);
                    Ok(())
                })
            })
            .unwrap();
        h.run();
        wait_ready(&mut h);
        h.run();
        h.run();
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        let moved = page.section_mark_geometry(&section).unwrap();
        assert!((trace_y(&moved) - old_y).abs() > 1.0, "the trace follows the moved parent");
        assert_mark_on_screen(&h, 0, page, &moved);
        let moved_pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        assert_ne!(moved_pdf, pdf);
    }

    #[test]
    fn standalone_section_attached_creation_aligns_and_omits_designation() {
        let path = flange_section_drawing(
            "attached-mark",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[60.,120.],"scale":2.}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        drawing.select_view(0, DimensionView::Instance(1));
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.query_all_by_label("Section contours").next().unwrap().click();
        h.run();
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let paper = paper_rect(&h, 0);

        // Top section below the parent centre attaches, aligns X and omits the designation at z=0.
        let below = sheet_screen(paper, sheet_size, [150., 80.]);
        hover_at(&mut h, below);
        let draft = draft_placed(h.state(), [150., 80.]);
        assert!(!draft.detached);
        assert_eq!(draft.side, Some(Side::Below));
        assert_eq!(draft.origin[0], 60.);
        let page = &h.state().pages()[0];
        let state = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap();
        let draft_preview = state.draft.as_ref().unwrap();
        assert!(draft_preview.preview.section_mark_geometry(page, &draft).unwrap().strokes.is_empty());
        click_at(&mut h, below);
        wait_ready(&mut h);
        h.run();
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let first = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        assert_eq!(first.section.as_ref().unwrap().letter.as_deref(), Some("А"));
        assert_eq!(first.side, Some(Side::Below));
        assert!(!first.detached);
        assert_eq!(first.origin[0], 60.);
        assert!(page.section_mark_geometry(&first).unwrap().strokes.is_empty());
        assert!(!page.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));

        // Bottom section above the parent centre attaches above and also omits the designation at z=0.
        h.state_mut().select_view(0, DimensionView::Instance(1));
        h.run();
        h.query_all_by_label("Section contours").next().unwrap().click();
        h.run();
        h.get_by_label("From −Z").click();
        h.run();
        let paper = paper_rect(&h, 0);
        let above = sheet_screen(paper, sheet_size, [150., 190.]);
        hover_at(&mut h, above);
        let draft = draft_placed(h.state(), [150., 190.]);
        assert!(!draft.detached);
        assert_eq!(draft.side, Some(Side::Above));
        assert_eq!(draft.origin[0], 60.);
        click_at(&mut h, above);
        wait_ready(&mut h);
        h.run();
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let sections: Vec<_> = page.views.iter().filter(|view| view.is_section()).cloned().collect();
        assert_eq!(sections.len(), 2);
        let second = sections.iter().find(|view| view.key() == DimensionView::Instance(3)).unwrap();
        assert_eq!(second.direction, ProjectionDirection::Bottom);
        assert_eq!(second.side, Some(Side::Above));
        assert!(!second.detached);
        assert_eq!(second.origin[0], 60.);
        assert_eq!(second.section.as_ref().unwrap().letter.as_deref(), Some("Б"));
        assert!(page.section_mark_geometry(second).unwrap().strokes.is_empty());
        let texts = screen_texts(&h);
        assert!(texts.iter().all(|(text, _)| text != "А\u{2014}А" && text != "Б\u{2014}Б"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_section_creation_survives_page_replacement_without_stale_contours() {
        let path = flange_section_drawing(
            "stale-create",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[60.,120.],"scale":2.}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        drawing.select_view(0, DimensionView::Instance(1));
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.query_all_by_label("Section contours").next().unwrap().click();
        h.run();
        let cursor = [200., 180.];
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        hover_at(&mut h, sheet_screen(paper, sheet_size, cursor));
        assert!(h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.is_some());
        let old_placed = draft_placed(h.state(), cursor);
        assert!(old_placed.detached, "above the parent centre a Top draft is free");
        let page = &h.state().pages()[0];
        let draft = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.as_ref().unwrap();
        let old_mark = draft.preview.section_mark_geometry(page, &old_placed).unwrap();
        assert_eq!((old_mark.strokes.len(), old_mark.texts.len()), (6, 3));
        assert_mark_on_screen(&h, 0, page, &old_mark);

        // A replacement page set keeps the active command but recomputes geometry for the new parent transform.
        h.state_mut()
            .session_edit(|session| {
                session.edit(|doc| {
                    let views = doc.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().ok_or("missing views")?;
                    let parent = views.iter_mut().find(|view| view.get("id") == Some(&serde_json::json!(1))).ok_or("missing parent")?;
                    parent["origin"] = serde_json::json!([90., 120.]);
                    Ok(())
                })
            })
            .unwrap();
        h.run();
        wait_ready(&mut h);
        h.run();
        let paper = paper_rect(&h, 0);
        let hover = sheet_screen(paper, sheet_size, cursor);
        hover_at(&mut h, hover);
        let page = &h.state().pages()[0];
        let state = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap();
        assert!(state.draft.is_some(), "{:?}", state.error);
        assert!(state.error.is_none());
        let new_placed = draft_placed(h.state(), cursor);
        let draft = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap().draft.as_ref().unwrap();
        let new_mark = draft.preview.section_mark_geometry(page, &new_placed).unwrap();
        assert_ne!(mark_lines(&new_mark), mark_lines(&old_mark), "the mark must follow the replaced parent page");
        assert_mark_on_screen(&h, 0, page, &new_mark);

        // Losing the parent support invalidates the cached preview and reports the cause.
        h.state_mut()
            .session_edit(|session| {
                session.edit(|doc| {
                    let views = doc.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().ok_or("missing views")?;
                    let parent = views.iter_mut().find(|view| view.get("id") == Some(&serde_json::json!(1))).ok_or("missing parent")?;
                    parent["support"] = serde_json::json!("00000000000000000000000000000000");
                    Ok(())
                })
            })
            .unwrap();
        h.run();
        wait_ready(&mut h);
        h.run();
        let state = h.state().view.creation.as_ref().unwrap().section.as_ref().unwrap();
        assert_eq!(state.error, Some(SupportError::ParentSupportLost));
        assert!(state.draft.is_none());
        assert!(preview_segments(&h).is_empty(), "stale section contours must not be previewed");
        let page = &h.state().pages()[0];
        let texts = screen_texts(&h);
        assert!(texts.iter().all(|(text, _)| text != "А\u{2014}А" && text != "А"), "stale mark texts must not be drawn: {texts:?}");
        let segments = color_segments(&h, layer_color(page, mcadr_drawing::sheet::DrawingElement::Contour));
        let paper = paper_rect(&h, 0);
        let close = |a: egui::Pos2, b: egui::Pos2| (a.x - b.x).abs() < 1.0 && (a.y - b.y).abs() < 1.0;
        for [from, to] in mark_lines(&new_mark) {
            let a = sheet_screen(paper, sheet_size, from);
            let b = sheet_screen(paper, sheet_size, to);
            assert!(
                !segments.iter().any(|[p, q]| (close(*p, a) && close(*q, b)) || (close(*p, b) && close(*q, a))),
                "stale mark line {from:?}->{to:?} must not be drawn"
            );
        }
        assert!(h.query_by_label("The parent view lost its support.").is_some());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_section_example_tree_panel_and_mixed_projection() {
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/flange-section.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(example, ctx, OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        drawing.select_view(0, DimensionView::Instance(2));
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1400., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(360.0);
                        drawing.show_tree(ui, &lang);
                    });
                    drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
                });
            },
            drawing,
        );
        h.run();
        assert!(h.query_all_by_label_contains("Section contours #2").next().is_some());
        assert!(h.query_all_by_label_contains("From +Z").next().is_some());
        assert!(h.query_all_by_label("From −Z").next().is_some());
        assert!(h.query_all_by_label("Offset, mm").next().is_some());
        let page = &h.state().pages()[0];
        let section = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        assert!(page.section_preview(&section).is_some());
        assert!(page.view_projection(&section).is_none());

        let mixed = flange_section_drawing(
            "mixed",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[40.,150.],"scale":2.},
                {"direction":"top","id":2,"parent":{"instance":1},"origin":[40.,200.],"scale":2.},
                {"direction":"top","id":3,"parent":{"instance":1},"origin":[120.,120.],"scale":2.,
                 "section":{"supports":{"kind":"axis"},"offset":0.0}}
            ]),
        );
        let mut drawing = Standalone::open(mixed.clone(), egui::Context::default(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let page = &drawing.pages()[0];
        let top = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        let section = page.views.iter().find(|view| view.key() == DimensionView::Instance(3)).unwrap().clone();
        assert!(page.lost_supports.is_empty(), "{:?}", page.lost_supports);
        assert!(page.view_projection(&top).is_some());
        assert!(page.section_preview(&top).is_none());
        assert!(page.view_projection(&section).is_none());
        assert!(page.section_preview(&section).is_some());
        assert!(page.strokes.iter().any(|stroke| matches!(stroke.geometry, Geometry::Line { .. })));
        std::fs::remove_dir_all(mixed.parent().unwrap()).unwrap();
    }

    fn temp_drawing(name: &str, views: serde_json::Value) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("datum-views-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings");
        std::fs::copy(root.join("variants/a.json"), dir.join("a.json")).unwrap();
        let mut doc: serde_json::Value = serde_json::from_str(include_str!("../../../../tests/drawings/variants/example.drawing.json")).unwrap();
        doc["sheets"].as_array_mut().unwrap().truncate(1);
        doc["sheets"][0]["metadata"][VIEWS_KEY] = views;
        let path = dir.join(format!("{name}.drawing.json"));
        std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        path
    }

    fn local_model_drawing(name: &str, views: serde_json::Value) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("datum-views-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("part.json"),
            serde_json::json!({
                "format": "datum/1",
                "features": [{"name": "part", "op": "prism", "polygon": [[0, 0], [40, 0], [40, 20], [0, 20]], "z0": 0, "z1": 10}]
            })
            .to_string(),
        )
        .unwrap();
        let drawing = serde_json::json!({
            "format": "datum-drawing/1",
            "source": "part.json",
            "sheets": [{
                "name": "sheet", "op": "drawing_sheet", "inputs": ["part"], "standard": "ESKD", "format": "A4",
                "metadata": {VIEWS_KEY: views}
            }]
        });
        let path = dir.join(format!("{name}.drawing.json"));
        std::fs::write(&path, serde_json::to_string_pretty(&drawing).unwrap()).unwrap();
        path
    }

    fn drawing_harness(path: PathBuf) -> egui_kittest::Harness<'static, Standalone> {
        let mut drawing = Standalone::open(path, egui::Context::default(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            move |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h
    }

    fn source_output() -> serde_json::Value {
        serde_json::json!({"document":"a.json","level":"02","output":"33ee5a75aed04872254146205ba50f0c"})
    }

    fn narrow_drawing(name: &str, views: serde_json::Value) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("datum-views-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("narrow.json"),
            r#"{"format":"datum/1","features":[{"name":"part","op":"prism","polygon":[[0,0],[4,0],[4,60],[0,60]],"z0":0,"z1":30}]}"#,
        )
        .unwrap();
        let path = dir.join(format!("{name}.drawing.json"));
        let drawing = serde_json::json!({
            "format":"datum-drawing/1",
            "source":"narrow.json",
            "sheets":[{
                "name":"sheet","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4",
                "metadata":{VIEWS_KEY:views}
            }]
        });
        std::fs::write(&path, serde_json::to_string_pretty(&drawing).unwrap()).unwrap();
        path
    }

    #[test]
    fn standalone_views_projection_follows_cursor_places_two_and_cancels() {
        let path = temp_drawing(
            "follows-cursor",
            serde_json::json!([
                {"direction":"front","origin":[30,180],"scale":1,"source":source_output()}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.get_by_label("Projected view").click();
        h.run();
        assert!(h.state().view.creation.is_some());
        assert!(!h.state().can_undo());

        let page = &h.state().pages()[0];
        let parent_key = DimensionView::Front;
        let parent = page.views.iter().find(|view| view.key() == parent_key).cloned().unwrap();
        let parent_size = page.targets[&parent_key].size;
        let sheet_size = page.sheet.size_mm;
        let parent_rect = [parent.origin[0], parent.origin[1], parent.origin[0] + parent_size[0], parent.origin[1] + parent_size[1]];
        let paper = paper_rect(&h, 0);
        let parent_center =
            sheet_screen(paper, sheet_size, [f64::midpoint(parent_rect[0], parent_rect[2]), f64::midpoint(parent_rect[1], parent_rect[3])]);
        click_at(&mut h, parent_center);
        assert_eq!(h.state().selection(), Some((0, parent_key)));
        assert!(!h.state().can_undo());
        assert!(h.state().view.creation.is_some());

        let right = [parent_rect[2] + 35., f64::midpoint(parent_rect[1], parent_rect[3])];
        let pos = screen_on(&h, 0, sheet_size, right);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().expect("projection preview after parent pick");
        assert_eq!(draft.view.direction, ProjectionDirection::Left);
        assert_eq!(draft.view.parent, Some(parent_key));
        assert_eq!(draft.view.id, Some(1));
        assert_eq!(draft.view.scale, parent.scale);
        let projection = Arc::clone(&draft.projection);
        let (min, max) = preview_local_bounds(&h, 0, sheet_size);
        assert!(max[0] > parent_rect[2], "left view preview is not to the right of the main view: {min:?}..{max:?}");
        assert!((f64::midpoint(min[1], max[1]) - f64::midpoint(parent_rect[1], parent_rect[3])).abs() < 0.5, "left view is not aligned vertically");
        assert!(!h.state().can_undo());

        let pos = screen_on(&h, 0, sheet_size, [right[0], parent_rect[3] - 25.]);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap();
        assert_eq!(draft.view.direction, ProjectionDirection::Left);
        assert!(Arc::ptr_eq(&projection, &draft.projection), "projection was recomputed inside one direction");

        let down = [f64::midpoint(parent_rect[0], parent_rect[2]), parent_rect[1] - 35.];
        let pos = screen_on(&h, 0, sheet_size, down);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap();
        assert_eq!(draft.view.direction, ProjectionDirection::Top);
        assert_eq!(draft.view.parent, Some(parent_key));
        assert_eq!(draft.view.id, Some(1));
        assert_eq!(draft.view.scale, parent.scale);
        let (min, max) = preview_local_bounds(&h, 0, sheet_size);
        assert!(max[1] < parent_rect[1], "top view preview is not below the main view: {min:?}..{max:?}");
        assert!((f64::midpoint(min[0], max[0]) - f64::midpoint(parent_rect[0], parent_rect[2])).abs() < 0.5, "top view is not aligned horizontally");
        assert!(!h.state().can_undo());

        let pos = screen_on(&h, 0, sheet_size, down);
        click_at(&mut h, pos);
        wait_ready(&mut h);
        assert_eq!(h.state().selection(), Some((0, parent_key)));
        let placed = h.state().pages()[0].views.iter().find(|view| view.key() == DimensionView::Instance(1)).cloned().expect("first placed view");
        assert_eq!(placed.direction, ProjectionDirection::Top);
        assert_eq!(placed.parent, Some(parent_key));
        assert_eq!(placed.origin[0], parent.origin[0]);
        assert_eq!(placed.scale, parent.scale);
        assert!(h.state().view.creation.is_some(), "projected view command ended after placing");

        let pos = screen_on(&h, 0, sheet_size, right);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap();
        assert_eq!(draft.view.direction, ProjectionDirection::Left);
        assert_eq!(draft.view.parent, Some(parent_key));
        assert_eq!(draft.view.id, Some(2));
        assert_eq!(draft.view.scale, parent.scale);
        let (min, max) = preview_local_bounds(&h, 0, sheet_size);
        assert!(max[0] > parent_rect[2], "second preview is not to the right: {min:?}..{max:?}");

        let pos = screen_on(&h, 0, sheet_size, right);
        click_at(&mut h, pos);
        wait_ready(&mut h);
        assert_eq!(h.state().selection(), Some((0, parent_key)));
        let placed = h.state().pages()[0].views.iter().find(|view| view.key() == DimensionView::Instance(2)).cloned().expect("second placed view");
        assert_eq!(placed.direction, ProjectionDirection::Left);
        assert_eq!(placed.parent, Some(parent_key));
        assert_eq!(placed.origin[1], parent.origin[1]);
        assert_eq!(placed.scale, parent.scale);
        assert!(h.state().view.creation.is_some(), "projected view command ended after the second placement");

        let pos = screen_on(&h, 0, sheet_size, down);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap();
        assert_eq!(draft.view.id, Some(3));
        assert_eq!(draft.view.parent, Some(parent_key));
        h.get_by_label("TOP").click();
        h.run();
        let pos = screen_on(&h, 0, sheet_size, right);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap();
        assert_eq!(draft.view.direction, ProjectionDirection::Top, "manual direction changed with the pointer");
        assert_eq!(draft.view.id, Some(3));

        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().view.creation.is_none());
        assert_eq!(h.state().pages()[0].views.len(), 3);
        assert!(h.state().can_undo());

        let mut drawing = h.into_state();
        drawing.undo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().len(), 2);
        drawing.undo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().len(), 1);
        assert!(!drawing.is_modified());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_projection_rolls_back_view_below_top() {
        let path = temp_drawing(
            "rolled-back",
            serde_json::json!([
                {"direction":"front","origin":[30,180],"scale":1,"source":source_output()},
                {"direction":"top","parent":"front","origin":[30,120],"scale":1}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.get_by_label("Projected view").click();
        h.run();
        assert!(h.state().view.creation.is_some());

        let page = &h.state().pages()[0];
        let parent_key = DimensionView::Top;
        let parent = page.views.iter().find(|view| view.key() == parent_key).cloned().unwrap();
        let parent_size = page.targets[&parent_key].size;
        let sheet_size = page.sheet.size_mm;
        let parent_rect = [parent.origin[0], parent.origin[1], parent.origin[0] + parent_size[0], parent.origin[1] + parent_size[1]];
        let center_x = f64::midpoint(parent_rect[0], parent_rect[2]);
        let paper = paper_rect(&h, 0);
        let parent_center = sheet_screen(paper, sheet_size, [center_x, f64::midpoint(parent_rect[1], parent_rect[3])]);
        click_at(&mut h, parent_center);
        assert_eq!(h.state().selection(), Some((0, parent_key)));
        assert!(!h.state().can_undo());

        let blocked = [center_x, parent_rect[3] + 35.];
        let free = [center_x, 240.];
        let below = [center_x, parent_rect[1] - 35.];
        let pos = screen_on(&h, 0, sheet_size, below);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap();
        assert_eq!(draft.view.direction, ProjectionDirection::Inclined { x_axis: [1., 0., 0.], normal: [0., 1., 0.] });
        assert_eq!(draft.view.parent, Some(parent_key));
        assert!(!h.state().can_undo());
        let before = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].clone();

        let pos = screen_on(&h, 0, sheet_size, blocked);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().expect("Front preview above Top");
        assert_eq!(draft.view.direction, ProjectionDirection::Front);
        assert_eq!(draft.view.parent, Some(parent_key));
        assert_eq!(draft.view.id, Some(1));
        assert_eq!(draft.view.scale, parent.scale);
        assert!(preview_segments(&h).is_empty(), "overlapping preview is still valid");
        click_at(&mut h, pos);
        assert_eq!(h.state().selection(), Some((0, parent_key)));
        assert!(h.state().view.creation.is_some(), "overlapping click ended the command");
        assert!(!h.state().can_undo());
        assert_eq!(h.state().pages()[0].views.len(), 2);
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], before);

        let pos = screen_on(&h, 0, sheet_size, free);
        hover_at(&mut h, pos);
        let draft = h.state().view.creation.as_ref().unwrap().draft.as_ref().expect("Front preview did not return");
        assert_eq!(draft.view.direction, ProjectionDirection::Front);
        assert_eq!(draft.view.parent, Some(parent_key));
        assert_eq!(draft.view.id, Some(1));
        assert_eq!(draft.view.scale, parent.scale);
        let (min, max) = preview_local_bounds(&h, 0, sheet_size);
        assert!(min[1] > parent_rect[3], "Front preview must be above Top, not below: {min:?}..{max:?}");

        click_at(&mut h, pos);
        wait_ready(&mut h);
        assert_eq!(h.state().selection(), Some((0, parent_key)));
        let placed =
            h.state().pages()[0].views.iter().find(|view| view.key() == DimensionView::Instance(1)).cloned().expect("placed Front above Top");
        assert_eq!(placed.direction, ProjectionDirection::Front);
        assert_eq!(placed.parent, Some(parent_key));
        assert_eq!(placed.origin[0], parent.origin[0]);
        assert!(placed.origin[1] > parent.origin[1], "Front was placed below Top");
        assert_eq!(placed.scale, parent.scale);
        assert!(h.state().view.creation.is_some());
        assert!(h.state().can_undo());

        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().view.creation.is_none());
        let mut drawing = h.into_state();
        drawing.undo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().len(), 2);
        assert!(!drawing.is_modified());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_projection_arrows_create_views_at_gap() {
        let path = temp_drawing(
            "arrow-gap",
            serde_json::json!([
                {"direction":"front","origin":[80,150],"scale":1,"source":source_output()}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let page = &h.state().pages()[0];
        let parent_key = DimensionView::Front;
        let parent = page.views.iter().find(|view| view.key() == parent_key).cloned().unwrap();
        let parent_size = page.targets[&parent_key].size;
        let sheet_size = page.sheet.size_mm;
        let parent_rect = [parent.origin[0], parent.origin[1], parent.origin[0] + parent_size[0], parent.origin[1] + parent_size[1]];
        let paper = paper_rect(&h, 0);
        let center = sheet_screen(paper, sheet_size, [f64::midpoint(parent_rect[0], parent_rect[2]), f64::midpoint(parent_rect[1], parent_rect[3])]);
        click_at(&mut h, center);
        assert_eq!(h.state().selection(), Some((0, parent_key)));
        assert!(!h.state().can_undo());
        let before = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].clone();

        h.get_by_label("Projected view").click();
        h.run();
        assert!(h.state().view.creation.is_some());
        h.key_press(egui::Key::ArrowDown);
        h.run();
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        assert!(h.state().view.creation.is_none(), "arrow projection must finish the open view command");
        let page = &h.state().pages()[0];
        let top = page.views.iter().find(|view| view.key() == DimensionView::Instance(1)).cloned().expect("Top from ArrowDown");
        let top_size = page.targets[&top.key()].size;
        assert_eq!(top.direction, ProjectionDirection::Top);
        assert_eq!(top.parent, Some(parent_key));
        assert_eq!(top.scale, parent.scale);
        assert_eq!(top.origin[0], parent.origin[0]);
        assert_eq!(top.origin[1], parent.origin[1] - 10. - top_size[1]);
        assert_eq!(h.state().selection(), Some((0, parent_key)));
        assert!(h.state().can_undo());

        h.key_press(egui::Key::ArrowLeft);
        h.run();
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let right = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).cloned().expect("Right from ArrowLeft");
        let right_size = page.targets[&right.key()].size;
        assert_eq!(right.direction, ProjectionDirection::Right);
        assert_eq!(right.parent, Some(parent_key));
        assert_eq!(right.scale, parent.scale);
        assert_eq!(right.origin[1], parent.origin[1]);
        assert_eq!(right.origin[0], parent.origin[0] - 10. - right_size[0]);
        assert_eq!(page.views.len(), 3);
        assert_eq!(h.state().selection(), Some((0, parent_key)));

        let two_views = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].clone();
        h.key_press(egui::Key::ArrowDown);
        h.run();
        wait_ready(&mut h);
        assert!(h.state().error_text().is_some(), "overlapping arrow projection must be rejected");
        assert_eq!(h.state().pages()[0].views.len(), 3);
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], two_views);

        let mut drawing = h.into_state();
        drawing.undo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().len(), 2);
        drawing.undo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], before);
        assert!(!drawing.can_undo());
        assert!(!drawing.is_modified());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_projection_sides_follow_eskd_for_all_standard_parents() {
        use ProjectionDirection::*;
        let origin = [20., 30.];
        let size = [40., 30.];
        let right = [65., 45.];
        let left = [15., 45.];
        let above = [40., 80.];
        let below = [40., 25.];
        let cases = [
            (Front, [("right", right, Some(Left)), ("left", left, Some(Right)), ("above", above, Some(Bottom)), ("below", below, Some(Top))]),
            (Top, [("right", right, None), ("left", left, None), ("above", above, Some(Front)), ("below", below, None)]),
            (Left, [("right", right, Some(Back)), ("left", left, Some(Front)), ("above", above, None), ("below", below, None)]),
            (Back, [("right", right, Some(Right)), ("left", left, Some(Left)), ("above", above, None), ("below", below, None)]),
            (Bottom, [("right", right, None), ("left", left, None), ("above", above, None), ("below", below, Some(Front))]),
            (Right, [("right", right, Some(Front)), ("left", left, Some(Back)), ("above", above, None), ("below", below, None)]),
        ];
        for (parent, sides) in cases {
            let view = View {
                support: None,
                plane: None,
                parent: None,
                section: None,
                auxiliary: None,
                local: None,
                detail: None,
                side: None,
                legacy_key: None,
                detached: false,
                id: None,
                direction: parent,
                origin,
                scale: 1.,
            };
            for (side, at, expected) in sides {
                let child = cursor_direction(&view, size, at).unwrap();
                if let Some(expected) = expected {
                    assert_eq!(child, expected);
                } else {
                    assert!(matches!(child, Inclined { .. }));
                }
                let axis = usize::from(side == "left" || side == "right");
                assert_eq!(parent.shared_axis(child), Some(axis));
                let reverse = match side {
                    "left" => Side::Right,
                    "right" => Side::Left,
                    "above" => Side::Below,
                    _ => Side::Above,
                };
                assert_eq!(side_direction(child, reverse), Some(parent));
            }
        }
    }

    fn drag_between(h: &mut egui_kittest::Harness<'_, Standalone>, from: egui::Pos2, to: egui::Pos2) {
        drag_between_with(h, from, to, egui::Modifiers::NONE);
    }

    fn drag_between_with(h: &mut egui_kittest::Harness<'_, Standalone>, from: egui::Pos2, to: egui::Pos2, modifiers: egui::Modifiers) {
        h.event(egui::Event::ModifiersChanged(modifiers));
        h.step();
        h.hover_at(from);
        h.step();
        h.run();
        h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers });
        h.step();
        for step in 1..=8 {
            let t = step as f32 / 8.0;
            h.event(egui::Event::PointerMoved(from + (to - from) * t));
            h.step();
        }
        h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers });
        h.step();
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        h.step();
        h.run();
    }

    fn drag_between_observed(
        h: &mut egui_kittest::Harness<'_, Standalone>,
        from: egui::Pos2,
        to: egui::Pos2,
        modifiers: egui::Modifiers,
        during: impl FnOnce(&egui_kittest::Harness<'_, Standalone>),
    ) {
        h.event(egui::Event::ModifiersChanged(modifiers));
        h.step();
        h.hover_at(from);
        h.step();
        h.run();
        h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers });
        h.step();
        for step in 1..=8 {
            let t = step as f32 / 8.0;
            h.event(egui::Event::PointerMoved(from + (to - from) * t));
            h.step();
        }
        h.run();
        during(h);
        h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers });
        h.step();
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        h.step();
        h.run();
    }

    fn metadata_view_origin(drawing: &Standalone, direction: &str) -> [f64; 2] {
        let views = drawing.doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap();
        let view = views.iter().find(|view| view["direction"] == direction).unwrap();
        let origin = view["origin"].as_array().unwrap();
        [origin[0].as_f64().unwrap(), origin[1].as_f64().unwrap()]
    }

    fn linked_views_drawing(name: &str) -> PathBuf {
        temp_drawing(
            name,
            serde_json::json!([
                {"direction":"front","origin":[30,180],"scale":1,"source":source_output()},
                {"direction":"top","parent":"front","origin":[30,120],"scale":1}
            ]),
        )
    }

    #[test]
    fn standalone_views_drag_moves_linked_family_one_undo_step() {
        let path = linked_views_drawing("drag-family");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let page = &h.state().pages()[0];
        let front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let size = page.targets[&DimensionView::Front].size;
        let center = [front.origin[0] + size[0] / 2.0, front.origin[1] + size[1] / 2.0];
        click_at(&mut h, sheet_screen(paper, sheet_size, center));
        assert_eq!(h.state().selection(), Some((0, DimensionView::Front)));
        assert!(!h.state().can_undo());

        let start_mm = [front.origin[0] + 10.0, front.origin[1] + 8.0];
        let delta = [20.0, 15.0];
        let end_mm = [start_mm[0] + delta[0], start_mm[1] + delta[1]];
        drag_between_with(&mut h, sheet_screen(paper, sheet_size, start_mm), sheet_screen(paper, sheet_size, end_mm), egui::Modifiers::CTRL);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());

        let page = &h.state().pages()[0];
        let moved_front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let moved_top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        assert!((moved_front.origin[0] - (front.origin[0] + delta[0])).abs() < 0.5, "front x: {:?}", moved_front.origin);
        assert!((moved_front.origin[1] - (front.origin[1] + delta[1])).abs() < 0.5, "front y: {:?}", moved_front.origin);
        assert!((moved_top.origin[0] - (30.0 + delta[0])).abs() < 0.5, "top x: {:?}", moved_top.origin);
        assert!((moved_top.origin[1] - (120.0 + delta[1])).abs() < 0.5, "top y: {:?}", moved_top.origin);
        assert!((moved_front.origin[0] - moved_top.origin[0]).abs() < 1e-6, "linked x alignment changed");
        assert_eq!(moved_top.parent, Some(DimensionView::Front));
        assert!(!moved_top.detached);
        assert_eq!(moved_top.scale, 1.0);
        assert_eq!(moved_front.scale, 1.0);
        assert_eq!(h.state().selection(), Some((0, DimensionView::Front)));

        let mut drawing = h.into_state();
        let moved_origin = metadata_view_origin(&drawing, "front");
        assert!((moved_origin[0] - (30.0 + delta[0])).abs() < 0.5, "metadata front: {moved_origin:?}");
        assert!((moved_origin[1] - (180.0 + delta[1])).abs() < 0.5, "metadata front: {moved_origin:?}");
        assert!(drawing.can_undo());
        drawing.undo().unwrap();
        assert!(!drawing.can_undo(), "move must be one undo step");
        assert!(!drawing.is_modified());
        assert_eq!(metadata_view_origin(&drawing, "front"), [30.0, 180.0]);
        assert_eq!(metadata_view_origin(&drawing, "top"), [30.0, 120.0]);
        drawing.redo().unwrap();
        let front_after = metadata_view_origin(&drawing, "front");
        let top_after = metadata_view_origin(&drawing, "top");
        assert!((front_after[0] - (30.0 + delta[0])).abs() < 0.5);
        assert!((front_after[1] - (180.0 + delta[1])).abs() < 0.5);
        assert!((top_after[0] - (30.0 + delta[0])).abs() < 0.5);
        assert!((top_after[1] - (120.0 + delta[1])).abs() < 0.5);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_drag_child_moves_whole_family() {
        let path = linked_views_drawing("drag-child");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let page = &h.state().pages()[0];
        let top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        let size = page.targets[&DimensionView::Top].size;
        let center = [top.origin[0] + size[0] / 2.0, top.origin[1] + size[1] / 2.0];
        let start_mm = [center[0] - 10.0, center[1] - 5.0];
        let delta = [12.0, 9.0];
        let end_mm = [start_mm[0] + delta[0], start_mm[1] + delta[1]];
        drag_between_with(&mut h, sheet_screen(paper, sheet_size, start_mm), sheet_screen(paper, sheet_size, end_mm), egui::Modifiers::CTRL);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());

        assert_eq!(h.state().selection(), Some((0, DimensionView::Top)));
        let page = &h.state().pages()[0];
        let front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        assert!((front.origin[0] - (30.0 + delta[0])).abs() < 0.5, "front x: {:?}", front.origin);
        assert!((front.origin[1] - (180.0 + delta[1])).abs() < 0.5, "front y: {:?}", front.origin);
        assert!((top.origin[0] - (30.0 + delta[0])).abs() < 0.5, "top x: {:?}", top.origin);
        assert!((top.origin[1] - (120.0 + delta[1])).abs() < 0.5, "top y: {:?}", top.origin);
        assert_eq!(top.parent, Some(DimensionView::Front));
        assert!(!top.detached);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_drag_without_ctrl_moves_only_current_view() {
        let path = linked_views_drawing("drag-single");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let page = &h.state().pages()[0];
        let front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let size = page.targets[&DimensionView::Front].size;
        let start_mm = [front.origin[0] + size[0] / 2.0, front.origin[1] + size[1] / 2.0];
        let delta = [16.0, 12.0];
        let end_mm = [start_mm[0] + delta[0], start_mm[1] + delta[1]];
        drag_between(&mut h, sheet_screen(paper, sheet_size, start_mm), sheet_screen(paper, sheet_size, end_mm));
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());

        let page = &h.state().pages()[0];
        let moved_front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        assert!((moved_front.origin[0] - (30.0 + delta[0])).abs() < 0.5, "front x: {:?}", moved_front.origin);
        assert!((moved_front.origin[1] - (180.0 + delta[1])).abs() < 0.5, "front y: {:?}", moved_front.origin);
        assert_eq!(top.origin, [30.0, 120.0], "linked view moved without Ctrl");
        assert!(top.detached, "direct child must detach to stay in place");
        assert_eq!(h.state().selection(), Some((0, DimensionView::Front)));

        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert!(!h.state().can_undo());
        let paper = paper_rect(&h, 0);
        let page = &h.state().pages()[0];
        let top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        let size = page.targets[&DimensionView::Top].size;
        let start_mm = [top.origin[0] + size[0] / 2.0, top.origin[1] + size[1] / 2.0];
        let delta = [10.0, -14.0];
        let end_mm = [start_mm[0] + delta[0], start_mm[1] + delta[1]];
        drag_between(&mut h, sheet_screen(paper, sheet_size, start_mm), sheet_screen(paper, sheet_size, end_mm));
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let moved_top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        assert_eq!(front.origin, [30.0, 180.0], "parent moved when dragging child without Ctrl");
        assert!((moved_top.origin[0] - (30.0 + delta[0])).abs() < 0.5, "top x: {:?}", moved_top.origin);
        assert!((moved_top.origin[1] - (120.0 + delta[1])).abs() < 0.5, "top y: {:?}", moved_top.origin);
        assert!(moved_top.detached);
        assert_eq!(moved_top.parent, Some(DimensionView::Front));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_drag_shift_moves_along_linked_axis() {
        let path = linked_views_drawing("drag-shift");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let page = &h.state().pages()[0];
        let top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        let size = page.targets[&DimensionView::Top].size;
        let start_mm = [top.origin[0] + size[0] / 2.0, top.origin[1] + size[1] / 2.0];
        let delta = [20.0, 15.0];
        let end_mm = [start_mm[0] + delta[0], start_mm[1] + delta[1]];
        drag_between_with(&mut h, sheet_screen(paper, sheet_size, start_mm), sheet_screen(paper, sheet_size, end_mm), egui::Modifiers::SHIFT);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());

        let page = &h.state().pages()[0];
        let front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let moved_top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        assert_eq!(front.origin, [30.0, 180.0]);
        assert!((moved_top.origin[0] - 30.0).abs() < 1e-6, "Shift moved Top off the linked vertical axis: {:?}", moved_top.origin);
        assert!((moved_top.origin[1] - (120.0 + delta[1])).abs() < 0.5, "top y: {:?}", moved_top.origin);
        assert!(!moved_top.detached, "Shift must keep the link alignment");
        assert_eq!(moved_top.parent, Some(DimensionView::Front));

        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        let paper = paper_rect(&h, 0);
        let page = &h.state().pages()[0];
        let front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let size = page.targets[&DimensionView::Front].size;
        let start_mm = [front.origin[0] + size[0] / 2.0, front.origin[1] + size[1] / 2.0];
        let end_mm = [start_mm[0] + delta[0], start_mm[1] + delta[1]];
        drag_between_with(&mut h, sheet_screen(paper, sheet_size, start_mm), sheet_screen(paper, sheet_size, end_mm), egui::Modifiers::SHIFT);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let moved_front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
        assert!((moved_front.origin[0] - 30.0).abs() < 1e-6, "Shift moved Front off the linked axis: {:?}", moved_front.origin);
        assert!((moved_front.origin[1] - (180.0 + delta[1])).abs() < 0.5, "front y: {:?}", moved_front.origin);
        assert_eq!(top.origin, [30.0, 120.0]);
        assert!(!top.detached);
        assert_eq!(top.parent, Some(DimensionView::Front));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_drag_outside_sheet_keeps_document_and_history() {
        let path = linked_views_drawing("drag-invalid");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let before = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].clone();
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let page = &h.state().pages()[0];
        let front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
        let size = page.targets[&DimensionView::Front].size;
        let start_mm = [front.origin[0] + size[0] / 2.0, front.origin[1] + size[1] / 2.0];
        // Left, right and bottom overflow stays rejected without history.
        let bottom = [0.0, -(front.origin[1] + 2.0)];
        let left = [-(front.origin[0] + 2.0), 0.0];
        let right = [sheet_size[0] + 2.0 - size[0] - front.origin[0], 0.0];
        for (name, delta) in [("bottom", bottom), ("left", left), ("right", right)] {
            let from = sheet_screen(paper, sheet_size, start_mm);
            let to = sheet_screen(paper, sheet_size, [start_mm[0] + delta[0], start_mm[1] + delta[1]]);
            drag_between(&mut h, from, to);
            h.run();
            assert!(!h.state().can_undo(), "{name} out-of-sheet move must not create history");
            assert!(!h.state().is_modified(), "{name} out-of-sheet move modified the drawing");
            assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], before, "{name} out-of-sheet move changed metadata");
            assert_eq!(h.state().pages()[0].views.iter().find(|v| v.key() == DimensionView::Front).cloned().unwrap().origin, [30.0, 180.0]);
        }

        // Moving above the top edge is accepted as one history step and can be undone.
        let delta = [0.0, sheet_size[1] - size[1] + 5.0 - front.origin[1]];
        let from = sheet_screen(paper, sheet_size, start_mm);
        let to = sheet_screen(paper, sheet_size, [start_mm[0] + delta[0], start_mm[1] + delta[1]]);
        drag_between(&mut h, from, to);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        assert!(h.state().can_undo(), "a move above the top edge must create history");
        assert!(h.state().is_modified());
        let moved = h.state().pages()[0].views.iter().find(|v| v.key() == DimensionView::Front).cloned().unwrap();
        assert!(moved.origin[1] + size[1] > sheet_size[1], "front must cross the top edge: {:?}", moved.origin);
        let metadata = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().clone();
        let metadata_front = metadata.iter().find(|view| view["direction"] == "front").unwrap();
        let origin = metadata_front["origin"].as_array().unwrap();
        assert!((origin[1].as_f64().unwrap() - (sheet_size[1] - size[1] + 5.0)).abs() < 0.5, "moved metadata: {metadata_front}");
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], before);
        assert_eq!(h.state().pages()[0].views.iter().find(|v| v.key() == DimensionView::Front).cloned().unwrap().origin, [30.0, 180.0]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_create_free_view_above_sheet_top_with_cursor_above_paper() {
        let dir = std::env::temp_dir().join(format!("datum-views-create-above-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        std::fs::write(
            &model,
            serde_json::json!({
                "format": "datum/1",
                "features": [{"name": "part", "op": "prism", "polygon": [[0, 0], [40, 0], [40, 20], [0, 20]], "z0": 0, "z1": 10}]
            })
            .to_string(),
        )
        .unwrap();
        let path = dir.join("create-above.drawing.json");
        DrawingSession::new_from_model(&path, &model).unwrap().save().unwrap();
        let mut h = drawing_harness(path.clone());
        h.get_by_label("Create view").click();
        h.run();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !h.state().creation_loaded() {
            assert!(std::time::Instant::now() < deadline, "source did not load");
            h.step();
            std::thread::yield_now();
        }
        h.run();
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let pos = sheet_screen(paper, sheet_size, [100., sheet_size[1] + 3.]);
        hover_at(&mut h, pos);
        assert!(!preview_segments(&h).is_empty(), "a cursor above the top edge must show a valid preview");
        assert!(preview_segments_of(&h, false).is_empty(), "a view above the top edge must preview green");
        click_at(&mut h, pos);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let [view] = page.views.as_slice() else { panic!("expected one created view") };
        assert!((view.origin[0] - 80.0).abs() < 0.5, "created origin: {:?}", view.origin);
        assert!((view.origin[1] - 295.0).abs() < 0.5, "created origin: {:?}", view.origin);
        let [_, height] = page.targets[&view.key()].size;
        assert!(view.origin[1] + height > sheet_size[1], "created view must cross the top edge: {:?}", view.origin);
        assert_eq!(h.state().selection(), Some((0, view.key())));
        assert!(h.state().can_undo());
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert!(h.state().pages()[0].views.is_empty(), "undo must remove the created view");
        assert!(!h.state().can_undo());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_arrow_up_projects_above_sheet_top() {
        let path = local_model_drawing("arrow-up-above", serde_json::json!([{"direction":"front","origin":[30,280],"scale":1}]));
        let mut h = drawing_harness(path.clone());
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let parent = h.state().pages()[0].views.iter().find(|v| v.key() == DimensionView::Front).cloned().unwrap();
        let parent_size = h.state().pages()[0].targets[&DimensionView::Front].size;
        let center = [parent.origin[0] + parent_size[0] / 2.0, parent.origin[1] + parent_size[1] / 2.0];
        click_at(&mut h, sheet_screen(paper, sheet_size, center));
        assert_eq!(h.state().selection(), Some((0, DimensionView::Front)));
        h.key_press(egui::Key::ArrowUp);
        h.run();
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        assert_eq!(page.views.len(), 2, "ArrowUp must add a projected view");
        let child = page.views.iter().find(|v| v.key() == DimensionView::Instance(1)).cloned().expect("ArrowUp child");
        let child_size = page.targets[&child.key()].size;
        assert_eq!(child.parent, Some(DimensionView::Front));
        assert_eq!(child.origin[0], parent.origin[0]);
        assert!(child.origin[1] > parent.origin[1] + parent_size[1], "child must sit above the parent: {:?}", child.origin);
        assert!(child.origin[1] + child_size[1] > sheet_size[1], "child must cross the top edge: {:?}", child.origin);
        assert!(h.state().can_undo());
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert_eq!(h.state().pages()[0].views.len(), 1);
        assert!(!h.state().can_undo());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_orientation_menu_accepts_contour_above_sheet_top() {
        let path = local_model_drawing("orient-above", serde_json::json!([{"direction":"front","origin":[30,285],"scale":1}]));
        let mut h = drawing_harness(path.clone());
        let paper = paper_rect(&h, 0);
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let parent = h.state().pages()[0].views.iter().find(|v| v.key() == DimensionView::Front).cloned().unwrap();
        let parent_size = h.state().pages()[0].targets[&DimensionView::Front].size;
        let center = [parent.origin[0] + parent_size[0] / 2.0, parent.origin[1] + parent_size[1] / 2.0];
        click_at(&mut h, sheet_screen(paper, sheet_size, center));
        assert_eq!(h.state().selection(), Some((0, DimensionView::Front)));
        h.get_by_label("Base view orientation").click();
        h.run();
        h.get_by_label("TOP").click();
        h.run();
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        let view = page.views[0].clone();
        assert_eq!(view.direction, ProjectionDirection::Top);
        let [_, height] = page.targets[&view.key()].size;
        assert!(view.origin[1] + height > sheet_size[1], "reoriented view must cross the top edge: {:?}", view.origin);
        assert!(h.state().can_undo());
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert_eq!(h.state().pages()[0].views[0].direction, ProjectionDirection::Front);
        assert!(!h.state().can_undo());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_move_shifts_dimensions_in_one_step() {
        let path = linked_views_drawing("move-dimensions");
        let mut doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let anchor = |id: &str| serde_json::json!({"id": id, "kind": "vertex"});
        doc["sheets"][0]["metadata"][METADATA_KEY] = serde_json::json!([
            {"view":"front","direction":"vertical","placement":[40,200],"anchors":[anchor("a"),anchor("b")]},
            {"view":"left","direction":"vertical","placement":[100,200],"anchors":[anchor("a"),anchor("b")]}
        ]);
        std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let page = &drawing.pages()[0];
        let name = page.name.clone();
        let old = page.views.clone();
        let delta = [10.0, 20.0];
        let moved: Vec<_> = old
            .iter()
            .map(|view| {
                let mut moved = view.clone();
                if matches!(moved.key(), DimensionView::Front | DimensionView::Top) {
                    moved.origin = [moved.origin[0] + delta[0], moved.origin[1] + delta[1]];
                }
                moved
            })
            .collect();
        drawing.move_views(&name, &old, moved).unwrap();
        let dimensions = drawing.doc().unwrap().sheets()[0]["metadata"][METADATA_KEY].as_array().unwrap();
        assert_eq!(dimensions[0]["placement"], serde_json::json!([50.0, 220.0]));
        assert_eq!(dimensions[1]["placement"], serde_json::json!([100, 200]));
        assert_eq!(metadata_view_origin(&drawing, "front"), [40.0, 200.0]);
        assert_eq!(metadata_view_origin(&drawing, "top"), [40.0, 140.0]);
        assert!(drawing.can_undo());
        drawing.undo().unwrap();
        assert!(!drawing.can_undo());
        assert_eq!(drawing.doc().unwrap().sheets()[0]["metadata"][METADATA_KEY][0]["placement"], serde_json::json!([40, 200]));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_projection_uses_exact_parent_on_mixed_sheet() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        let parent = DimensionView::Instance(2);
        drawing.select_view(1, parent);
        let mut cmd = Command::new(true, None);
        cmd.direction = Some(ProjectionDirection::Left);
        let (page, view) = drawing.selected_view().unwrap();
        cmd.prepare(page, Some(view.clone()), 6, None, 0).unwrap();
        assert!(Arc::ptr_eq(&cmd.draft.as_ref().unwrap().output, &page.targets[&parent].value));
        drawing.view.creation = Some(cmd);
        let placed = place(&mut drawing, &ctx, [20., 150.]);
        let doc = drawing.doc().unwrap();
        assert_eq!(doc.view_source(1, placed.key()).unwrap().unwrap().level.as_deref(), Some("02"));
        assert_eq!(placed.origin[1], view.origin[1]);
        assert_eq!(drawing.pages()[1].targets[&placed.key()].level.as_deref(), Some("02"));
    }

    #[test]
    fn standalone_views_drag_mixed_sources_uses_each_group_projection_and_history() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        drawing.select_sheet(1);
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let sheet = 1;
        let key1 = DimensionView::Instance(1);
        let key2 = DimensionView::Instance(2);
        let key3 = DimensionView::Instance(3);
        let key4 = DimensionView::Instance(4);
        let (sheet_size, view1, view2, top3, top4, level1, level2) = {
            let page = &h.state().pages()[sheet];
            let view1 = page.views.iter().find(|view| view.key() == key1).cloned().unwrap();
            let view2 = page.views.iter().find(|view| view.key() == key2).cloned().unwrap();
            let top3 = page.views.iter().find(|view| view.key() == key3).cloned().unwrap();
            let top4 = page.views.iter().find(|view| view.key() == key4).cloned().unwrap();
            assert_eq!(page.targets[&key1].size, [60., 15.]);
            assert_eq!(page.targets[&key2].size, [60., 30.]);
            assert_eq!(page.targets[&key1].level.as_deref(), Some("01"));
            assert_eq!(page.targets[&key2].level.as_deref(), Some("02"));
            assert_eq!(view1.origin, [42., 218.]);
            assert_eq!(view2.origin, [123., 218.]);
            assert_eq!(top3.origin, [42., 170.]);
            assert_eq!(top4.origin, [123., 170.]);
            (page.sheet.size_mm, view1, view2, top3, top4, page.targets[&key1].level.clone(), page.targets[&key2].level.clone())
        };
        let original_metadata = h.state().doc().unwrap().sheets()[sheet]["metadata"].clone();
        let center = [view1.origin[0] + 30., view1.origin[1] + 7.5];
        let paper = paper_rect(&h, sheet);
        let overflow_x = sheet_size[0] + 2. - 60. - view1.origin[0];
        drag_between(&mut h, sheet_screen(paper, sheet_size, center), sheet_screen(paper, sheet_size, [center[0] + overflow_x, center[1]]));
        h.run();
        assert!(!h.state().can_undo(), "right-edge overflow drag must not create history");
        assert!(!h.state().is_modified());
        assert_eq!(h.state().doc().unwrap().sheets()[sheet]["metadata"], original_metadata);

        let delta = [10., 10.];
        let from = sheet_screen(paper, sheet_size, center);
        let to = sheet_screen(paper, sheet_size, [center[0] + delta[0], center[1] + delta[1]]);
        drag_between_observed(&mut h, from, to, egui::Modifiers::NONE, |h| {
            let (min, max) = preview_local_bounds(h, sheet, sheet_size);
            let expected_min = [view1.origin[0] + delta[0], view1.origin[1] + delta[1]];
            let expected_max = [expected_min[0] + 60., expected_min[1] + 15.];
            assert!(
                (min[0] - expected_min[0]).abs() < 0.5 && (min[1] - expected_min[1]).abs() < 0.5,
                "preview min {min:?}, expected {expected_min:?}"
            );
            assert!(
                (max[0] - expected_max[0]).abs() < 0.5 && (max[1] - expected_max[1]).abs() < 0.5,
                "preview max {max:?}, expected {expected_max:?}"
            );
            assert!((max[1] - min[1] - 15.).abs() < 0.5, "preview used another execution: {min:?}..{max:?}");
        });
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        assert!(h.state().can_undo());
        let actual = {
            let page = &h.state().pages()[sheet];
            let moved1 = page.views.iter().find(|view| view.key() == key1).cloned().unwrap();
            let moved2 = page.views.iter().find(|view| view.key() == key2).cloned().unwrap();
            let moved3 = page.views.iter().find(|view| view.key() == key3).cloned().unwrap();
            let moved4 = page.views.iter().find(|view| view.key() == key4).cloned().unwrap();
            let actual = [moved1.origin[0] - view1.origin[0], moved1.origin[1] - view1.origin[1]];
            assert!((actual[0] - delta[0]).abs() < 0.5 && (actual[1] - delta[1]).abs() < 0.5, "Instance(1) moved by {actual:?}");
            assert_eq!(moved2.origin, view2.origin, "another Front instance moved");
            assert_eq!(moved3.origin, top3.origin, "child Top must stay in place");
            assert!(moved3.detached, "misaligned child Top must detach");
            assert_eq!(moved4.origin, top4.origin, "another group's Top moved");
            assert!(!moved2.detached && !moved4.detached);
            assert_eq!(page.targets[&key1].size, [60., 15.]);
            assert_eq!(page.targets[&key2].size, [60., 30.]);
            assert_eq!(page.targets[&key1].level, level1);
            assert_eq!(page.targets[&key2].level, level2);
            actual
        };
        let doc = h.state().doc().unwrap();
        let dimensions = doc.sheets()[sheet]["metadata"][METADATA_KEY].as_array().unwrap();
        let placement = |index: usize| {
            let values = dimensions[index]["placement"].as_array().unwrap();
            [values[0].as_f64().unwrap(), values[1].as_f64().unwrap()]
        };
        let first = placement(0);
        assert!(
            (first[0] - (32. + actual[0])).abs() < 1e-6 && (first[1] - (225. + actual[1])).abs() < 1e-6,
            "Instance(1) dimension did not move: {first:?}"
        );
        assert_eq!(placement(1), [194., 225.]);
        assert_eq!(placement(2), [145., 122.]);

        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert_eq!(h.state().doc().unwrap().sheets()[sheet]["metadata"], original_metadata);
        {
            let page = &h.state().pages()[sheet];
            assert_eq!(page.views.iter().find(|view| view.key() == key1).cloned().unwrap().origin, view1.origin);
            assert!(!page.views.iter().find(|view| view.key() == key3).cloned().unwrap().detached);
        }
        h.state_mut().redo().unwrap();
        wait_ready(&mut h);
        {
            let page = &h.state().pages()[sheet];
            let moved1 = page.views.iter().find(|view| view.key() == key1).cloned().unwrap();
            assert!((moved1.origin[0] - (view1.origin[0] + actual[0])).abs() < 1e-6);
            assert!((moved1.origin[1] - (view1.origin[1] + actual[1])).abs() < 1e-6);
            assert!(page.views.iter().find(|view| view.key() == key3).cloned().unwrap().detached);
        }
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert_eq!(h.state().doc().unwrap().sheets()[sheet]["metadata"], original_metadata);

        let paper = paper_rect(&h, sheet);
        let ctrl_delta = [8., 8.];
        let from = sheet_screen(paper, sheet_size, center);
        let to = sheet_screen(paper, sheet_size, [center[0] + ctrl_delta[0], center[1] + ctrl_delta[1]]);
        drag_between_with(&mut h, from, to, egui::Modifiers::CTRL);
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let actual_ctrl = {
            let page = &h.state().pages()[sheet];
            let moved1 = page.views.iter().find(|view| view.key() == key1).cloned().unwrap();
            let moved2 = page.views.iter().find(|view| view.key() == key2).cloned().unwrap();
            let moved3 = page.views.iter().find(|view| view.key() == key3).cloned().unwrap();
            let moved4 = page.views.iter().find(|view| view.key() == key4).cloned().unwrap();
            let actual = [moved1.origin[0] - view1.origin[0], moved1.origin[1] - view1.origin[1]];
            assert!((actual[0] - ctrl_delta[0]).abs() < 0.5 && (actual[1] - ctrl_delta[1]).abs() < 0.5, "Ctrl group moved by {actual:?}");
            assert!(!moved3.detached, "Ctrl must keep the linked family together");
            assert!(
                (moved3.origin[0] - (top3.origin[0] + actual[0])).abs() < 1e-6 && (moved3.origin[1] - (top3.origin[1] + actual[1])).abs() < 1e-6,
                "child Top did not follow the Ctrl group: {:?}",
                moved3.origin
            );
            assert_eq!(moved2.origin, view2.origin);
            assert_eq!(moved4.origin, top4.origin);
            assert_eq!(page.targets[&key1].size, [60., 15.]);
            assert_eq!(page.targets[&key2].size, [60., 30.]);
            actual
        };
        let doc = h.state().doc().unwrap();
        let dimensions = doc.sheets()[sheet]["metadata"][METADATA_KEY].as_array().unwrap();
        let placement = |index: usize| {
            let values = dimensions[index]["placement"].as_array().unwrap();
            [values[0].as_f64().unwrap(), values[1].as_f64().unwrap()]
        };
        let first = placement(0);
        assert!(
            (first[0] - (32. + actual_ctrl[0])).abs() < 1e-6 && (first[1] - (225. + actual_ctrl[1])).abs() < 1e-6,
            "Ctrl group dimension did not move: {first:?}"
        );
        assert_eq!(placement(1), [194., 225.]);
        assert_eq!(placement(2), [145., 122.]);
    }

    #[test]
    fn standalone_views_drag_shift_chooses_axis_when_two_axes_are_linked() {
        let path = temp_drawing(
            "drag-shift-two-axes",
            serde_json::json!([
                {"direction":"front","origin":[30,180],"scale":1,"source":source_output()},
                {"direction":"top","parent":"front","origin":[30,120],"scale":1},
                {"direction":"left","parent":"front","origin":[110,180],"scale":1}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let (sheet_size, front, top, left, front_size) = {
            let page = &h.state().pages()[0];
            let front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
            let top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
            let left = page.views.iter().find(|view| view.key() == DimensionView::Left).cloned().unwrap();
            assert_eq!(page.targets[&DimensionView::Front].size, [60., 30.]);
            assert_eq!(page.targets[&DimensionView::Left].size, [30., 30.]);
            assert_eq!(top.origin, [30., 120.]);
            assert_eq!(left.origin, [110., 180.]);
            (page.sheet.size_mm, front, top, left, page.targets[&DimensionView::Front].size)
        };
        let original_metadata = h.state().doc().unwrap().sheets()[0]["metadata"].clone();
        let start = [front.origin[0] + front_size[0] / 2., front.origin[1] + front_size[1] / 2.];
        let paper = paper_rect(&h, 0);
        let horizontal = [20., 10.];
        let from = sheet_screen(paper, sheet_size, start);
        let to = sheet_screen(paper, sheet_size, [start[0] + horizontal[0], start[1] + horizontal[1]]);
        drag_between_observed(&mut h, from, to, egui::Modifiers::SHIFT, |h| {
            let (min, max) = preview_local_bounds(h, 0, sheet_size);
            let expected_min = [front.origin[0] + horizontal[0], front.origin[1]];
            let expected_max = [expected_min[0] + front_size[0], expected_min[1] + front_size[1]];
            assert!((min[0] - expected_min[0]).abs() < 0.5, "Shift preview x: {min:?} expected {expected_min:?}");
            assert!((min[1] - expected_min[1]).abs() < 0.5, "Shift preview locked the wrong axis: {min:?}");
            assert!((max[0] - expected_max[0]).abs() < 0.5 && (max[1] - expected_max[1]).abs() < 0.5);
        });
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        {
            let page = &h.state().pages()[0];
            let moved_front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
            let moved_top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
            let moved_left = page.views.iter().find(|view| view.key() == DimensionView::Left).cloned().unwrap();
            assert!((moved_front.origin[0] - (front.origin[0] + horizontal[0])).abs() < 0.5, "{:?}", moved_front.origin);
            assert!((moved_front.origin[1] - front.origin[1]).abs() < 1e-6, "horizontal Shift moved Y: {:?}", moved_front.origin);
            assert_eq!(moved_top.origin, top.origin, "Top must stay on a horizontal Shift move");
            assert!(moved_top.detached, "Top alignment in X was broken and must detach");
            assert_eq!(moved_left.origin, left.origin, "Left must stay on a horizontal Shift move");
            assert!(!moved_left.detached, "Left alignment in Y is intact and must stay linked");
        }
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"], original_metadata);
        {
            let page = &h.state().pages()[0];
            assert_eq!(page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap().origin, front.origin);
            let mtop = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
            let mleft = page.views.iter().find(|view| view.key() == DimensionView::Left).cloned().unwrap();
            assert!(!mtop.detached && !mleft.detached);
        }

        let paper = paper_rect(&h, 0);
        let vertical = [10., 20.];
        let from = sheet_screen(paper, sheet_size, start);
        let to = sheet_screen(paper, sheet_size, [start[0] + vertical[0], start[1] + vertical[1]]);
        drag_between_observed(&mut h, from, to, egui::Modifiers::SHIFT, |h| {
            let (min, max) = preview_local_bounds(h, 0, sheet_size);
            let expected_min = [front.origin[0], front.origin[1] + vertical[1]];
            let expected_max = [expected_min[0] + front_size[0], expected_min[1] + front_size[1]];
            assert!((min[0] - expected_min[0]).abs() < 0.5, "vertical Shift preview moved X: {min:?}");
            assert!((min[1] - expected_min[1]).abs() < 0.5, "{min:?} expected {expected_min:?}");
            assert!((max[0] - expected_max[0]).abs() < 0.5 && (max[1] - expected_max[1]).abs() < 0.5);
        });
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        {
            let page = &h.state().pages()[0];
            let moved_front = page.views.iter().find(|view| view.key() == DimensionView::Front).cloned().unwrap();
            let moved_top = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
            let moved_left = page.views.iter().find(|view| view.key() == DimensionView::Left).cloned().unwrap();
            assert!((moved_front.origin[0] - front.origin[0]).abs() < 1e-6, "vertical Shift moved X: {:?}", moved_front.origin);
            assert!((moved_front.origin[1] - (front.origin[1] + vertical[1])).abs() < 0.5, "{:?}", moved_front.origin);
            assert_eq!(moved_top.origin, top.origin, "Top must stay on a vertical Shift move");
            assert!(!moved_top.detached, "Top alignment in X is intact and must stay linked");
            assert_eq!(moved_left.origin, left.origin, "Left must stay on a vertical Shift move");
            assert!(moved_left.detached, "Left alignment in Y was broken and must detach");
        }
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"], original_metadata);
        {
            let page = &h.state().pages()[0];
            let mtop = page.views.iter().find(|view| view.key() == DimensionView::Top).cloned().unwrap();
            let mleft = page.views.iter().find(|view| view.key() == DimensionView::Left).cloned().unwrap();
            assert!(!mtop.detached && !mleft.detached);
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_arrow_projection_rejects_label_overlap_without_history() {
        let path = narrow_drawing(
            "label-overlap",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[80,150],"scale":1},
                {"direction":"front","id":2,"origin":[84,110],"scale":1}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        drawing.select_view(0, DimensionView::Instance(1));
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let before = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].clone();
        assert_eq!(h.state().selection(), Some((0, DimensionView::Instance(1))));
        h.key_press(egui::Key::ArrowDown);
        h.run();
        assert!(h.state().error_text().is_some(), "arrow projection overlapping a label must be rejected");
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], before);
        assert_eq!(h.state().pages()[0].views.len(), 2);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_drag_keeps_narrow_scale_label_inside_sheet() {
        let path = narrow_drawing("drag-label-edge", serde_json::json!([{"direction":"front","id":1,"origin":[80,150],"scale":1}]));
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let before = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].clone();
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let paper = paper_rect(&h, 0);
        let start = [82., 165.];
        for (name, end) in [("right", [207.98, 165.]), ("left", [2.02, 165.])] {
            let from = sheet_screen(paper, sheet_size, start);
            let to = sheet_screen(paper, sheet_size, end);
            drag_between_observed(&mut h, from, to, egui::Modifiers::NONE, |h| {
                assert!(preview_segments(h).is_empty(), "{name} edge drew a valid preview");
                assert!(!preview_segments_of(h, false).is_empty(), "{name} edge preview must be red");
            });
            assert!(!h.state().can_undo(), "{name} edge move was saved");
            assert!(!h.state().is_modified());
            assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], before);
            assert_eq!(h.state().pages()[0].views[0].origin, [80., 150.]);
        }

        let from = sheet_screen(paper, sheet_size, start);
        let to = sheet_screen(paper, sheet_size, [207.5, 165.]);
        drag_between_observed(&mut h, from, to, egui::Modifiers::NONE, |h| {
            assert!(!preview_segments(h).is_empty(), "an inside position must show the preview");
            assert!(preview_segments_of(h, false).is_empty(), "an inside position must be valid");
        });
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let moved = h.state().pages()[0].views[0].clone();
        assert!((moved.origin[0] - 205.5).abs() < 0.5, "unexpected edge origin: {:?}", moved.origin);
        let preview = h.state().pages()[0].projection(mcadr_model::drawing::ProjectionDirection::Front).unwrap();
        let label = preview.label_bounds(&moved).unwrap();
        assert!(moved.origin[0] + preview.view_size(&moved)[0] <= sheet_size[0]);
        assert!(label[2] <= sheet_size[0], "label must stay inside the sheet: {label:?}");
        assert!(h.state().can_undo());
        assert!(h.state().is_modified());
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert_eq!(h.state().pages()[0].views[0].origin, [80., 150.]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn standalone_views_drag_ctrl_checks_every_moved_view_label() {
        let path = narrow_drawing(
            "drag-label-ctrl",
            serde_json::json!([
                {"direction":"front","id":1,"origin":[80,150],"scale":1},
                {"direction":"top","parent":{"instance":1},"detached":true,"id":2,"origin":[204,110],"scale":1}
            ]),
        );
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 900.]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        let before = h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].clone();
        let sheet_size = h.state().pages()[0].sheet.size_mm;
        let paper = paper_rect(&h, 0);
        let start = [82., 165.];
        let from = sheet_screen(paper, sheet_size, start);
        let to = sheet_screen(paper, sheet_size, [83.98, 165.]);
        drag_between_observed(&mut h, from, to, egui::Modifiers::CTRL, |h| {
            assert!(preview_segments(h).is_empty(), "a child label outside the sheet was accepted");
            assert!(!preview_segments_of(h, false).is_empty(), "invalid Ctrl preview must be red");
        });
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY], before);
        assert_eq!(h.state().pages()[0].views[0].origin, [80., 150.]);
        assert_eq!(h.state().pages()[0].views[1].origin, [204., 110.]);

        let from = sheet_screen(paper, sheet_size, start);
        let to = sheet_screen(paper, sheet_size, [62., 165.]);
        drag_between_observed(&mut h, from, to, egui::Modifiers::CTRL, |h| {
            assert!(!preview_segments(h).is_empty());
            assert!(preview_segments_of(h, false).is_empty());
        });
        wait_ready(&mut h);
        assert!(h.state().error_text().is_none(), "{:?}", h.state().error_text());
        let page = &h.state().pages()[0];
        assert!((page.views[0].origin[0] - 60.).abs() < 0.5, "{:?}", page.views[0].origin);
        assert!((page.views[1].origin[0] - 184.).abs() < 0.5, "{:?}", page.views[1].origin);
        assert!(h.state().can_undo());
        h.state_mut().undo().unwrap();
        wait_ready(&mut h);
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert_eq!(h.state().pages()[0].views[0].origin, [80., 150.]);
        assert_eq!(h.state().pages()[0].views[1].origin, [204., 110.]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    fn open_model_entry(path: &Path, level: Option<&str>, part: Option<&str>, output: Option<&str>) -> crate::app::OpenModelFixture {
        let doc = mcadr_model::parse_doc(&std::fs::read_to_string(path).unwrap()).unwrap();
        crate::app::OpenModelFixture {
            path: path.to_path_buf(),
            level: level.map(str::to_owned),
            part: part.map(str::to_owned),
            output: output.map(str::to_owned),
            camera: Camera::default(),
            doc: Some(doc),
        }
    }

    fn open_model_entry_camera(
        path: &Path,
        level: Option<&str>,
        part: Option<&str>,
        output: Option<&str>,
        camera: Camera,
    ) -> crate::app::OpenModelFixture {
        let mut fixture = open_model_entry(path, level, part, output);
        fixture.camera = camera;
        fixture
    }

    struct ViewHarness<'a> {
        h: egui_kittest::Harness<'a, Standalone>,
        calls: std::rc::Rc<std::cell::Cell<usize>>,
    }

    fn view_harness(drawing: Standalone, models: OpenModels) -> ViewHarness<'static> {
        let supplied = std::rc::Rc::new(std::cell::RefCell::new(Some(models)));
        let calls = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let source = std::rc::Rc::clone(&supplied);
        let counted = std::rc::Rc::clone(&calls);
        let lang = I18n::of("en");
        let h = egui_kittest::Harness::builder().with_size([1400., 500.]).build_ui_state(
            move |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                drawing.show(
                    ui,
                    &BTreeMap::new(),
                    &lang,
                    |_| panic!("file dialog must not open"),
                    || {
                        counted.set(counted.get() + 1);
                        source.borrow_mut().take().unwrap_or_default()
                    },
                );
            },
            drawing,
        );
        ViewHarness { h, calls }
    }

    impl ViewHarness<'_> {
        fn start_create(&mut self) {
            self.h.run();
            self.h.get_by_label("Create view").click();
        }

        fn create_view(&mut self) {
            self.start_create();
            self.wait_for("source did not load", |drawing| {
                drawing.view.creation.as_ref().and_then(|cmd| cmd.source.as_ref()).and_then(|source| source.outputs.as_ref()).is_some()
            });
        }

        fn wait_for(&mut self, what: &str, done: impl Fn(&Standalone) -> bool) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                self.h.step();
                if done(self.h.state()) {
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "{what}: {:?}", self.h.state().error_text());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            self.h.run();
        }

        fn choose_open_model(&mut self, name: &str) {
            self.h.get_all_by_role(egui::accesskit::Role::ComboBox).next().unwrap().click();
            self.h.run();
            self.h.get_by_label(name).click();
        }
    }

    #[test]
    fn standalone_views_default_to_open_model_active_body_without_dialog() {
        let dir = std::env::temp_dir().join(format!("datum-views-default-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/a.json"), &model).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        let models = OpenModels::for_test(vec![open_model_entry(&model, None, Some("part1"), Some("part1"))], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        assert!(v.h.state().error_text().is_none(), "{:?}", v.h.state().error_text());
        assert_eq!(v.calls.get(), 1, "open models are captured once, not every frame");
        {
            let cmd = v.h.state().view.creation.as_ref().unwrap();
            let source = cmd.source.as_ref().unwrap();
            assert_eq!(source.open.len(), 1);
            let out = source.outputs.as_ref().unwrap();
            assert_eq!(out.path, model);
            assert_eq!(out.level, None);
            assert_eq!(out.selected, 2, "active body part1 is not the default first choice");
            assert_eq!(out.choices[out.selected].0, "part1");
            assert_eq!(out.choices[out.selected].1.level, None);
            let draft = cmd.draft.as_ref().expect("projection preview from default source");
            assert_eq!(draft.source.as_ref(), Some(&out.choices[out.selected].1));
        }

        v.h.get_all_by_role(egui::accesskit::Role::ComboBox).nth(1).unwrap().click();
        v.h.run();
        v.h.get_by_label("02").click();
        v.wait_for("level change did not load", |drawing| {
            drawing
                .view
                .creation
                .as_ref()
                .and_then(|cmd| cmd.source.as_ref())
                .and_then(|source| source.outputs.as_ref())
                .is_some_and(|out| out.level.as_deref() == Some("02"))
        });
        assert_eq!(v.calls.get(), 2, "manual level change refreshes the source snapshot once");
        let cmd = v.h.state().view.creation.as_ref().unwrap();
        let out = cmd.source.as_ref().unwrap().outputs.as_ref().unwrap();
        assert_eq!(out.level.as_deref(), Some("02"));
        assert_eq!(out.choices[out.selected].0, "part3");
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_default_to_open_model_active_level() {
        let dir = std::env::temp_dir().join(format!("datum-views-default-level-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/a.json"), &model).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        let models = OpenModels::for_test(vec![open_model_entry(&model, Some("02"), Some("part3"), Some("part3"))], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        let cmd = v.h.state().view.creation.as_ref().unwrap();
        let out = cmd.source.as_ref().unwrap().outputs.as_ref().unwrap();
        assert_eq!(out.level.as_deref(), Some("02"));
        assert_eq!(out.choices[out.selected].0, "part3");
        assert_eq!(out.choices[out.selected].1.level.as_deref(), Some("02"));
        let draft = cmd.draft.as_ref().expect("projection preview from active level");
        assert_eq!(draft.source.as_ref().unwrap().level.as_deref(), Some("02"));
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_linked_drawing_keeps_its_source_over_open_models() {
        let dir = std::env::temp_dir().join(format!("datum-views-linked-default-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let linked = dir.join("linked.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/b.json"), &linked).unwrap();
        let other = dir.join("other.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/a.json"), &other).unwrap();
        let path = dir.join("sheet.drawing.json");
        DrawingSession::new_from_model(&path, &linked).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        let models = OpenModels::for_test(vec![open_model_entry(&other, None, None, None)], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        assert!(v.h.state().error_text().is_none(), "{:?}", v.h.state().error_text());
        assert!(v.h.query_by_label("Open models").is_some(), "a linked drawing still offers the open models list");
        {
            let cmd = v.h.state().view.creation.as_ref().unwrap();
            let source = cmd.source.as_ref().unwrap();
            assert_eq!(source.open.len(), 1);
            let out = source.outputs.as_ref().unwrap();
            assert_eq!(out.path, linked);
            assert_eq!(out.level, None);
            let draft = cmd.draft.as_ref().expect("projection preview from linked source");
            assert_eq!(draft.source.as_ref().unwrap().document, Path::new("linked.json"));
        }

        v.choose_open_model("other.json");
        let expected = other.clone();
        v.wait_for("open model switch did not load", move |drawing| {
            drawing
                .view
                .creation
                .as_ref()
                .and_then(|cmd| cmd.source.as_ref())
                .and_then(|source| source.outputs.as_ref())
                .is_some_and(|out| out.path == expected)
        });
        assert!(v.h.state().error_text().is_none(), "{:?}", v.h.state().error_text());
        let cmd = v.h.state().view.creation.as_ref().unwrap();
        let out = cmd.source.as_ref().unwrap().outputs.as_ref().unwrap();
        assert_eq!(out.path, other);
        let draft = cmd.draft.as_ref().expect("preview after switching open model from the list");
        assert_eq!(draft.source.as_ref().unwrap().document, Path::new("other.json"));
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_open_models_list_remains_after_first_source_error() {
        let dir = std::env::temp_dir().join(format!("datum-views-source-error-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.json");
        let other = dir.join("other.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/b.json"), &other).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        let models = OpenModels::for_test(
            vec![
                crate::app::OpenModelFixture { path: missing, level: None, part: None, output: None, camera: Camera::default(), doc: None },
                open_model_entry(&other, None, None, None),
            ],
            Some(0),
        );
        let mut v = view_harness(drawing, models);
        v.start_create();
        v.wait_for("missing source error did not arrive", |drawing| drawing.view.creation.as_ref().is_some_and(|cmd| cmd.error.is_some()));
        {
            let cmd = v.h.state().view.creation.as_ref().unwrap();
            assert!(cmd.source.as_ref().unwrap().outputs.is_none());
            assert!(cmd.source.as_ref().unwrap().pending.is_none());
        }
        assert!(v.h.query_by_label("Open models").is_some(), "the open models list stays available after an error");
        v.choose_open_model("other.json");
        let expected = other.clone();
        v.wait_for("replacement open model did not load", move |drawing| {
            drawing
                .view
                .creation
                .as_ref()
                .and_then(|cmd| cmd.source.as_ref())
                .and_then(|source| source.outputs.as_ref())
                .is_some_and(|out| out.path == expected)
        });
        assert!(v.h.state().error_text().is_none(), "{:?}", v.h.state().error_text());
        let cmd = v.h.state().view.creation.as_ref().unwrap();
        assert!(cmd.error.is_none());
        let out = cmd.source.as_ref().unwrap().outputs.as_ref().unwrap();
        assert_eq!(out.path, other);
        let draft = cmd.draft.as_ref().expect("preview from replacement open model");
        assert_eq!(draft.source.as_ref().unwrap().document, Path::new("other.json"));
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_default_direction_is_left_from_open_model_camera_and_reopens() {
        let dir = std::env::temp_dir().join(format!("datum-views-camera-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        let original = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/a.json")).unwrap();
        std::fs::write(&model, &original).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        let camera = Camera::view("left").unwrap();
        let models = OpenModels::for_test(vec![open_model_entry_camera(&model, None, Some("part1"), Some("part1"), camera)], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        assert!(v.h.state().error_text().is_none(), "{:?}", v.h.state().error_text());
        {
            let cmd = v.h.state().view.creation.as_ref().unwrap();
            assert_eq!(cmd.direction, Some(ProjectionDirection::Left));
            assert_eq!(cmd.draft.as_ref().expect("preview").view.direction, ProjectionDirection::Left);
        }
        let placed = place(v.h.state_mut(), &ctx, [100., 200.]);
        assert_eq!(placed.direction, ProjectionDirection::Left);
        v.h.state_mut().save().unwrap();
        assert_eq!(std::fs::read(&model).unwrap(), original, "the model is untouched");
        drop(v);
        let doc = DrawingDocument::open(&path).unwrap();
        let preview = DrawingPreview::default().render(&doc).unwrap();
        assert_eq!(preview.pages[0].views[0].direction, ProjectionDirection::Left);
        let mut reopened = Standalone::open(path.clone(), ctx, OpenModels::default());
        reopened.wait_preview();
        assert!(reopened.error_text().is_none(), "{:?}", reopened.error_text());
        assert_eq!(reopened.pages()[0].views[0].direction, ProjectionDirection::Left);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_default_direction_keeps_rolled_camera_as_inclined() {
        let dir = std::env::temp_dir().join(format!("datum-views-camera-rolled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/a.json"), &model).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        let mut camera = Camera::view("front").unwrap();
        let [right, up] = camera.rolled(1);
        camera.set(right, up);
        let expected = ProjectionDirection::Inclined { x_axis: camera.right.into(), normal: camera.back().into() };
        let models = OpenModels::for_test(vec![open_model_entry_camera(&model, None, None, None, camera)], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        let cmd = v.h.state().view.creation.as_ref().unwrap();
        assert_eq!(cmd.direction, Some(expected), "a rolled front camera is not rounded to Front");
        assert_eq!(cmd.draft.as_ref().expect("preview").view.direction, expected);
        assert!(v.h.query_by_label("Inclined").is_some(), "the arbitrary direction stays visible beside the six standard views");
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_direction_picks_face_plane_and_origin_update_preview_before_placement() {
        let dir = std::env::temp_dir().join(format!("datum-views-direction-picks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        let original = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/plane_through_line.json")).unwrap();
        std::fs::write(&model, &original).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        let models = OpenModels::for_test(vec![open_model_entry(&model, None, None, None)], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();

        let (body_name, face, face_direction, plane_id, plane_direction) = {
            let out = v.h.state().view.creation.as_ref().unwrap().source.as_ref().unwrap().outputs.as_ref().unwrap();
            let (name, _, value) = out.choices.get(out.selected).unwrap();
            let body = value.body().expect("source body");
            let (face, face_direction) = body
                .faces()
                .iter()
                .find_map(|face| {
                    let direction = ViewReference(face.id).direction(body).ok()?;
                    matches!(direction, ProjectionDirection::Inclined { .. }).then_some((face.id, direction))
                })
                .expect("inclined planar face");
            let joint = out.work_planes.get("joint").expect("inclined work plane");
            assert!(matches!(joint.direction, ProjectionDirection::Inclined { .. }));
            (name.clone(), face, face_direction, joint.reference, joint.direction)
        };

        let pick = DirectionPick::Face { body: body_name, face, point: Vec3::ZERO };
        assert!(v.h.state_mut().pick_direction(pick.clone()));
        v.h.run();
        {
            let cmd = v.h.state().view.creation.as_ref().unwrap();
            let draft = cmd.draft.as_ref().expect("face preview");
            assert_eq!(draft.view.direction, face_direction);
            assert_eq!(draft.view.support, Some(ViewReference(face)));
            assert_eq!(draft.view.plane, None);
        }

        assert!(v.h.state_mut().pick_direction(DirectionPick::Work("joint".into())));
        v.h.run();
        {
            let cmd = v.h.state().view.creation.as_ref().unwrap();
            let draft = cmd.draft.as_ref().expect("work plane preview");
            assert_eq!(draft.view.direction, plane_direction);
            assert_eq!(draft.view.plane, Some(plane_id));
            assert_eq!(draft.view.support, None);
        }

        let origin = ProjectionDirection::from_plane(&mcadr_ops::OriginPlane::Xz.plane());
        assert!(v.h.state_mut().pick_direction(DirectionPick::Origin(mcadr_ops::OriginPlane::Xz)));
        v.h.run();
        {
            let cmd = v.h.state().view.creation.as_ref().unwrap();
            let draft = cmd.draft.as_ref().expect("origin plane preview");
            assert_eq!(draft.view.direction, origin);
            assert_eq!(draft.view.support, None);
            assert_eq!(draft.view.plane, None);
        }

        assert!(v.h.state_mut().pick_direction(pick));
        v.h.run();
        assert_eq!(v.h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap().view.direction, face_direction);
        let placed = place(v.h.state_mut(), &ctx, [100., 200.]);
        assert_eq!(placed.direction, face_direction);
        assert_eq!(placed.support, Some(ViewReference(face)));
        v.h.state_mut().save().unwrap();
        assert_eq!(std::fs::read(&model).unwrap(), original, "the model is untouched");
        drop(v);
        let doc = DrawingDocument::open(&path).unwrap();
        assert_eq!(doc.sheets()[0]["metadata"][VIEWS_KEY][0]["direction"], serde_json::to_value(face_direction).unwrap());
        let preview = DrawingPreview::default().render(&doc).unwrap();
        assert!(preview.pages[0].lost_supports.is_empty());
        assert_eq!(preview.pages[0].views[0].direction, face_direction);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_open_model_escape_cancels_without_changes() {
        let dir = std::env::temp_dir().join(format!("datum-views-open-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        let original = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/a.json")).unwrap();
        std::fs::write(&model, &original).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        let camera = Camera::view("left").unwrap();
        let models = OpenModels::for_test(vec![open_model_entry_camera(&model, None, None, None, camera)], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        assert_eq!(v.h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap().view.direction, ProjectionDirection::Left);
        v.h.key_press(egui::Key::Escape);
        v.h.run();
        assert!(v.h.state().view.creation.is_none());
        assert!(!v.h.state().picking_direction());
        assert!(!v.h.state().can_undo());
        assert!(!v.h.state().is_modified());
        assert!(v.h.state().pages()[0].views.is_empty());
        assert_eq!(std::fs::read(&model).unwrap(), original);
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_work_plane_direction_and_reference_survive_reopen() {
        let dir = std::env::temp_dir().join(format!("datum-views-work-plane-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/plane_through_line.json"), &model).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        let models = OpenModels::for_test(vec![open_model_entry(&model, None, None, None)], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        let (plane_id, plane_direction) = {
            let out = v.h.state().view.creation.as_ref().unwrap().source.as_ref().unwrap().outputs.as_ref().unwrap();
            let joint = out.work_planes.get("joint").expect("joint work plane");
            (joint.reference, joint.direction)
        };
        v.h.get_by_label("Planes").click();
        v.h.run();
        v.h.get_by_label("joint").click();
        v.h.run();
        let cmd = v.h.state().view.creation.as_ref().unwrap();
        assert_eq!(cmd.direction, Some(plane_direction));
        let draft = cmd.draft.as_ref().expect("menu work plane preview");
        assert_eq!(draft.view.direction, plane_direction);
        assert_eq!(draft.view.plane, Some(plane_id));
        assert_eq!(draft.view.support, None);
        let placed = place(v.h.state_mut(), &ctx, [100., 200.]);
        assert_eq!(placed.direction, plane_direction);
        assert_eq!(placed.plane, Some(plane_id));
        v.h.state_mut().save().unwrap();
        drop(v);
        let doc = DrawingDocument::open(&path).unwrap();
        let preview = DrawingPreview::default().render(&doc).unwrap();
        assert!(preview.pages[0].lost_supports.is_empty(), "{:?}", preview.pages[0].lost_supports);
        assert_eq!(preview.pages[0].views[0].direction, plane_direction);
        assert_eq!(preview.pages[0].views[0].plane, Some(plane_id));
        let mut reopened = Standalone::open(path.clone(), ctx, OpenModels::default());
        reopened.wait_preview();
        assert!(reopened.error_text().is_none(), "{:?}", reopened.error_text());
        assert!(reopened.pages()[0].lost_supports.is_empty(), "{:?}", reopened.pages()[0].lost_supports);
        assert_eq!(reopened.pages()[0].views[0].direction, plane_direction);
        assert_eq!(reopened.pages()[0].views[0].plane, Some(plane_id));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_source_changes_reset_support_plane_and_draft() {
        let dir = std::env::temp_dir().join(format!("datum-views-source-reset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/a.json"), &model).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        let models = OpenModels::for_test(vec![open_model_entry(&model, None, Some("part3"), Some("part3"))], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        let (body_name, face) = {
            let out = v.h.state().view.creation.as_ref().unwrap().source.as_ref().unwrap().outputs.as_ref().unwrap();
            let (name, _, value) = out.choices.get(out.selected).unwrap();
            let body = value.body().expect("source body");
            (name.clone(), body.faces()[0].id)
        };
        assert!(v.h.state_mut().pick_direction(DirectionPick::Face { body: body_name, face, point: Vec3::ZERO }));
        v.h.run();
        assert_eq!(v.h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap().view.support, Some(ViewReference(face)));

        v.h.get_all_by_role(egui::accesskit::Role::ComboBox).nth(2).unwrap().click();
        v.h.run();
        v.h.get_by_label("part1").click();
        v.h.run();
        let cmd = v.h.state().view.creation.as_ref().unwrap();
        let draft = cmd.draft.as_ref().expect("new body draft");
        assert_eq!(
            cmd.source.as_ref().unwrap().outputs.as_ref().unwrap().choices[cmd.source.as_ref().unwrap().outputs.as_ref().unwrap().selected].0,
            "part1"
        );
        assert_eq!(draft.view.support, None, "body change clears the face support");
        assert_eq!(draft.view.plane, None);

        assert!(v.h.state_mut().pick_direction(DirectionPick::Origin(mcadr_ops::OriginPlane::Xz)));
        v.h.run();
        assert!(v.h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap().view.support.is_none());
        v.h.get_all_by_role(egui::accesskit::Role::ComboBox).nth(1).unwrap().click();
        v.h.run();
        v.h.get_by_label("01").click();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            v.h.step();
            if v.h
                .state()
                .view
                .creation
                .as_ref()
                .and_then(|cmd| cmd.source.as_ref())
                .and_then(|source| source.outputs.as_ref())
                .is_some_and(|out| out.level.as_deref() == Some("01"))
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "level change did not load");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        v.h.run();
        let cmd = v.h.state().view.creation.as_ref().unwrap();
        let draft = cmd.draft.as_ref().expect("new level draft");
        assert_eq!(draft.view.support, None);
        assert_eq!(draft.view.plane, None);
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_direct_3d_ignores_stale_selected_view_isolation() {
        let dir = std::env::temp_dir().join(format!("datum-views-stale-isolation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/a.json"), &model).unwrap();
        let path = dir.join("empty.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx, OpenModels::default());
        drawing.wait_preview();
        let models = OpenModels::for_test(vec![open_model_entry(&model, None, None, None)], Some(0));
        let mut v = view_harness(drawing, models);
        v.create_view();
        let (name, value) = {
            let out = v.h.state().view.creation.as_ref().unwrap().source.as_ref().unwrap().outputs.as_ref().unwrap();
            let (name, _, value) = out.choices.get(out.selected).unwrap();
            (name.clone(), value.clone())
        };
        v.h.state_mut().isolation = Some(crate::app::Isolation::from_output(&value, &name, None, Camera::default()));
        assert!(v.h.state_mut().visible_output().is_none(), "old selected-view isolation must not cover direct 3D creation");
        assert!(v.h.state_mut().pick_direction(DirectionPick::Cube([-1, 0, 0])));
        v.h.run();
        assert_eq!(v.h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap().view.direction, ProjectionDirection::Left);
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_model_sketch_window_selects_places_updates_undoes_and_exports_pdf() {
        let dir = std::env::temp_dir().join(format!("datum-view-linked-sketch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        let model_text = r#"{"format":"datum/1","parameters":{"d":10},"features":[{"name":"outline","op":"sketch","sketch":{"points":{"o":[0,0]},"circles":{"c":{"center":"o","diameter":"d"}}}}]}"#;
        std::fs::write(&model, model_text).unwrap();
        let path = dir.join("linked.drawing.json");
        DrawingSession::new_empty(&path).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        let lang = I18n::of("en");
        let picked = model.clone();
        let mut h = egui_kittest::Harness::builder().with_size([1100., 800.]).build_ui_state(
            |ui, d: &mut Standalone| {
                ui.horizontal(|ui| d.toolbar(ui, &lang));
                d.show(ui, &BTreeMap::new(), &lang, |_| Some(picked.clone()), OpenModels::default);
            },
            drawing,
        );
        h.run();
        assert!(!h.state().sketch_view_tool_active());
        h.get_by_label("Model sketch").click();
        h.run();
        assert!(h.state().sketch_view_tool_active());
        h.get_by_label("Choose model file…").click();
        h.run();
        assert!(h.query_by_label("Click the sheet to place the sketch · Esc to cancel").is_some());
        let paper = paper_rect(&h, 0);
        let size = h.state().pages()[0].sheet.size_mm;
        click_at(&mut h, sheet_screen(paper, size, [100., 120.]));
        h.run();
        let views = h.state().doc().unwrap().sketch_views(0).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].document, Path::new("part.json"));
        assert_eq!(views[0].scale, 1.0);
        assert!((views[0].origin[0] - 100.0).abs() < 2.0 && (views[0].origin[1] - 120.0).abs() < 2.0, "{:?}", views[0].origin);
        h.state_mut().wait_preview();
        let radii = |drawing: &Standalone| {
            let mut values: Vec<f64> = drawing
                .pages()
                .first()
                .unwrap()
                .strokes
                .iter()
                .filter_map(|stroke| match stroke.geometry {
                    mcadr_drawing::pdf::Geometry::Arc { radius_mm, .. } => Some(radius_mm),
                    _ => None,
                })
                .collect();
            values.sort_by(f64::total_cmp);
            values
        };
        assert_eq!(radii(h.state()), [5.0]);

        h.state_mut().set_view_scale(Some(2.0));
        h.run();
        click_at(&mut h, sheet_screen(paper, size, [150., 120.]));
        h.run();
        let views = h.state().doc().unwrap().sketch_views(0).unwrap();
        assert_eq!(views.len(), 2);
        assert_eq!(views[1].scale, 2.0);
        h.state_mut().wait_preview();
        assert_eq!(radii(h.state()), [2.5, 5.0]);

        h.key_press(egui::Key::Escape);
        h.run();
        assert!(!h.state().sketch_view_tool_active(), "Esc cancels sketch view placement");
        h.state_mut().undo().unwrap();
        assert_eq!(h.state().doc().unwrap().sketch_views(0).unwrap().len(), 1);
        h.state_mut().undo().unwrap();
        assert!(h.state().doc().unwrap().sketch_views(0).unwrap().is_empty());
        h.state_mut().redo().unwrap();
        h.state_mut().redo().unwrap();
        assert_eq!(h.state().doc().unwrap().sketch_views(0).unwrap().len(), 2);

        h.state_mut().save().unwrap();
        assert!(!h.state().is_modified(), "refresh must not open a native discard prompt");
        let changed = model_text.replace("\"d\":10", "\"d\":20");
        std::fs::write(&model, changed).unwrap();
        h.get_by_label("Refresh drawing").click();
        wait_ready(&mut h);
        assert_eq!(radii(h.state()), [5.0, 10.0]);
        let mut drawing = h.into_state();
        drawing.save().unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["sheets"][0]["metadata"][mcadr_model::drawing::SKETCH_VIEWS_KEY].as_array().unwrap().len(), 2);
        let pdf = dir.join("linked.pdf");
        mcadr_model::drawing::write_pdf_files([path.as_path()], None, None, &pdf, Default::default()).unwrap();
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
