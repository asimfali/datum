//! The Edge tool of the model view (D295, D296): the sketch fillet's keys (D240, D283)
//! over the part's straight corners and flat caps. A trial follows the selection until Enter.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use datum_brep::TopoId;
use datum_math::Vec3;
use datum_math::expr::{ExprError, Num};
use datum_ops::EdgeMode;
use serde_json::{Value as Json, json};

use crate::actions::Act;
use crate::app::{Request, Viewer, definition, in_rect, sphere};
use crate::dims::value_of;
use crate::fillet::Second;
use crate::presets::Dimension;
use crate::scene::{BodyMesh, Scene};

pub(in crate::app) enum EdgeTargets {
    CornersAndFaces,
    Straight,
    Visible,
}

/// What the cursor is over: a corner edge, or a flat cap with its corner edges.
pub(in crate::app) enum EdgeHover {
    Edge { body: usize, id: TopoId, ends: [Vec3; 2], base: Option<TopoId> },
    Face { body: usize, id: TopoId, edges: Vec<[Vec3; 2]> },
}

impl EdgeHover {
    fn body(&self) -> usize {
        match self {
            Self::Edge { body, .. } | Self::Face { body, .. } => *body,
        }
    }

    fn lines(&self) -> Vec<[Vec3; 2]> {
        match self {
            Self::Edge { ends, .. } => vec![*ends],
            Self::Face { edges, .. } => edges.clone(),
        }
    }
}

#[derive(Default, Clone)]
struct Targets {
    bases: BTreeMap<TopoId, TopoId>,
    edges: BTreeSet<TopoId>,
    faces: BTreeSet<TopoId>,
    excluded: BTreeSet<TopoId>,
}

impl Targets {
    fn from_feature(feature: &Json) -> Self {
        let read = |list: &str, single: &str| {
            feature[list].as_array().into_iter().flatten().chain(feature.get(single)).filter_map(|v| TopoId::parse(v.as_str()?)).collect()
        };
        let bases = feature["base_faces"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(edge, face)| Some((TopoId::parse(edge)?, TopoId::parse(face.as_str()?)?)))
            .collect();
        Self { bases, edges: read("edges", "edge"), faces: read("faces", "face"), excluded: read("exclude_edges", "") }
    }

    fn face_edges<'a>(faces: &'a BTreeSet<TopoId>, mesh: &'a BodyMesh) -> impl Iterator<Item = TopoId> + 'a {
        faces.iter().filter_map(|face| mesh.finish_edges_of.get(face)).flatten().map(|&ix| mesh.finish_edges[ix].id)
    }

    fn effective(&self, mesh: &BodyMesh) -> BTreeSet<TopoId> {
        self.edges.iter().copied().chain(Self::face_edges(&self.faces, mesh)).filter(|id| !self.excluded.contains(id)).collect()
    }

    fn click(&mut self, hover: &EdgeHover, mesh: &BodyMesh, adding: bool) {
        if !adding {
            *self = Self::default();
        }
        match *hover {
            EdgeHover::Face { id, .. } => {
                if !self.faces.remove(&id) {
                    self.faces.insert(id);
                }
                self.excluded.retain(|id| self.edges.contains(id) || Self::face_edges(&self.faces, mesh).any(|edge| edge == *id));
            }
            EdgeHover::Edge { id, base, .. } => {
                if let Some(face) = base {
                    self.bases.entry(id).or_insert(face);
                }
                let via_face = Self::face_edges(&self.faces, mesh).any(|edge| edge == id);
                if self.excluded.remove(&id) {
                    if !via_face {
                        self.edges.insert(id);
                    }
                } else if self.edges.remove(&id) || via_face {
                    if via_face {
                        self.excluded.insert(id);
                    }
                } else {
                    self.edges.insert(id);
                }
            }
        }
    }

    fn write(&self, mut params: Json) -> Json {
        let ids = |set: &BTreeSet<TopoId>| set.iter().map(|id| format!("{id:?}")).collect::<Vec<_>>();
        params["edges"] = json!(ids(&self.edges));
        params["faces"] = json!(ids(&self.faces));
        params["exclude_edges"] = json!(ids(&self.excluded));
        params
    }
}

#[derive(Clone)]
struct Selection {
    body: String,
    targets: Targets,
}

struct Edit {
    feature: String,
    fresh: bool,
}

#[derive(Default)]
pub(in crate::app) struct EdgeFinishForm {
    selection: Option<Selection>,
    mode: EdgeMode,
    text: String,
    // Retain a two-part expression while Tab temporarily shows a fillet.
    pair: Option<String>,
    swap: bool,
    field: Option<String>,
    edit: Option<Edit>,
    sent: Option<(&'static str, Json)>,
    applying: bool,
}

impl EdgeFinishForm {
    pub(in crate::app) fn editing(name: String, feature: &Json) -> Self {
        let mut text = definition(&feature["size"]);
        for (key, suffix) in [("second", ""), ("angle_deg", "°")] {
            if !feature[key].is_null() {
                text = format!("{text}×{}{suffix}", definition(&feature[key]));
            }
        }
        Self {
            selection: Some(Selection { body: feature["inputs"][0].as_str().unwrap_or_default().into(), targets: Targets::from_feature(feature) }),
            mode: serde_json::from_value(feature["mode"].clone()).unwrap_or_default(),
            text,
            edit: Some(Edit { feature: name, fresh: true }),
            ..Self::default()
        }
    }

    pub(in crate::app) fn edited(&self) -> Option<&String> {
        self.edit.as_ref().map(|e| &e.feature)
    }

    fn toggle(&mut self, input: Option<&FinishInput>) {
        self.mode = match self.mode {
            EdgeMode::Chamfer => {
                if let Some(((first, _), Some(_))) = input {
                    self.pair = Some(std::mem::replace(&mut self.text, definition(first)));
                }
                EdgeMode::Fillet
            }
            EdgeMode::Fillet => {
                if let Some(text) = self.pair.take() {
                    self.text = text;
                }
                EdgeMode::Chamfer
            }
        };
    }
}

type FinishInput = ((Json, f64), Option<Second>);

struct Trial<'a> {
    mesh: &'a BodyMesh,
    selection: Cow<'a, Selection>,
    bases: BTreeMap<TopoId, TopoId>,
    size: Json,
    second: Option<Second>,
}

impl Viewer {
    pub(in crate::app) fn open_edge_finish(&mut self) {
        if self.docs[self.active].edge_finish.is_some() {
            self.close_edge_finish();
            return;
        }
        self.leave();
        self.docs[self.active].flange = None;
        self.docs[self.active].flange_edges.clear();
        self.docs[self.active].picking = None;
        self.docs[self.active].under = None;
        self.docs[self.active].plane_draft = None;
        self.docs[self.active].edge_hover = None;
        self.docs[self.active].edge_finish = Some(EdgeFinishForm::default());
    }

    pub(in crate::app) fn close_edge_finish(&mut self) {
        if self.docs[self.active].edge_finish.take().is_some() {
            self.docs[self.active].edge_hover = None;
            self.send(Request::Preview(None));
        }
    }

    pub(in crate::app) fn edge_finish_applied(&mut self, applied: bool) {
        let Some(f) = self.docs[self.active].edge_finish.as_mut().filter(|f| f.applying) else { return };
        if applied && f.edit.is_some() {
            self.docs[self.active].edge_finish = None;
            self.docs[self.active].edge_hover = None;
        } else {
            f.applying = false;
            f.sent = None;
            if applied {
                f.selection = None;
            }
        }
    }

    pub(in crate::app) fn edge_finish_is_picking(&self) -> bool {
        self.docs[self.active].edge_finish.is_some()
    }

    /// The edit picks its own input, even if later operations removed some of its edges.
    fn edge_finish_meshes(&self) -> Option<&[Arc<BodyMesh>]> {
        let base = &self.docs[self.active].model.as_ref()?.edge_base;
        if let Some(edit) = self.docs[self.active].edge_finish.as_ref()?.edit.as_ref() {
            let (name, mesh) = base.edit.as_ref()?;
            (name == &edit.feature).then(|| std::slice::from_ref(mesh))
        } else {
            Some(&base.meshes)
        }
    }

    /// The hover and, on a click, the change to the draft selection.
    pub(in crate::app) fn edge_finish_picker(&mut self, rect: egui::Rect, response: &egui::Response) -> Option<Vec<[Vec3; 2]>> {
        self.docs[self.active].edge_hover =
            response.hover_pos().or(response.interact_pointer_pos()).and_then(|cursor| self.edge_finish_at(rect, cursor));
        if response.clicked() {
            let adding = response.ctx.input(|i| crate::select::adding(&i.modifiers));
            self.edge_finish_click(adding);
        }
        self.docs[self.active].edge_hover.as_ref().map(EdgeHover::lines)
    }

    fn edge_finish_click(&mut self, adding: bool) {
        let Some(body) = self.docs[self.active].edge_hover.as_ref().map(EdgeHover::body) else { return };
        let Some(mesh) = self.edge_finish_meshes().and_then(|meshes| meshes.get(body)).cloned() else { return };
        let d = &mut self.docs[self.active];
        let Some(hover) = &d.edge_hover else { return };
        let Some(f) = d.edge_finish.as_mut().filter(|f| !f.applying) else { return };
        if f.edit.is_some() {
            if adding && let Some(selection) = &mut f.selection {
                selection.targets.click(hover, &mesh, true);
            }
            return;
        }
        let Some(body) = d.model.as_ref().and_then(|m| m.edge_base.bodies.get(hover.body())) else { return };
        if let Some(selection) = &mut f.selection {
            if &selection.body == body {
                selection.targets.click(hover, &mesh, adding);
                return;
            }
            if adding {
                return;
            }
        }
        let mut targets = Targets::default();
        targets.click(hover, &mesh, false);
        f.selection = Some(Selection { body: body.clone(), targets });
    }

    pub(in crate::app) fn edge_finish_selection(&self) -> Option<Vec<[Vec3; 2]>> {
        let f = self.docs[self.active].edge_finish.as_ref()?;
        let selection = f.selection.as_ref()?;
        let mesh = self.selection_mesh(selection)?;
        let selected = selection.targets.effective(mesh);
        Some(mesh.finish_edges.iter().filter(|edge| selected.contains(&edge.id)).map(|edge| edge.ends).collect())
    }

    fn selection_mesh(&self, selection: &Selection) -> Option<&BodyMesh> {
        let d = &self.docs[self.active];
        let base = &d.model.as_ref()?.edge_base;
        let ix = if d.edge_finish.as_ref()?.edit.is_some() { 0 } else { base.bodies.iter().position(|body| body == &selection.body)? };
        Some(self.edge_finish_meshes()?.get(ix)?)
    }

    fn finish_input(&self) -> Option<FinishInput> {
        let f = self.docs[self.active].edge_finish.as_ref()?;
        let text = f.field.as_deref().unwrap_or(&f.text);
        let measured = |text: &str| {
            let value = value_of(text);
            let size = self.resolved(&value);
            (size.is_finite() && size > 0.).then_some((value, size))
        };
        if f.mode == EdgeMode::Chamfer { crate::fillet::parse(text, measured) } else { Some((measured(text)?, None)) }
    }

    fn finish_trial(&self) -> Option<Trial<'_>> {
        let d = &self.docs[self.active];
        let f = d.edge_finish.as_ref()?;
        let ((size, number), second) = self.finish_input()?;
        let (selection, mesh) = if let Some(selection) = &f.selection {
            (Cow::Borrowed(selection), self.selection_mesh(selection)?)
        } else {
            let hover = d.edge_hover.as_ref()?;
            let mesh = self.edge_finish_meshes()?.get(hover.body())?.as_ref();
            let mut targets = Targets::default();
            targets.click(hover, mesh, false);
            let body = d.model.as_ref()?.edge_base.bodies.get(hover.body())?.clone();
            (Cow::Owned(Selection { body, targets }), mesh)
        };
        let selected = selection.targets.effective(mesh);
        if selected.is_empty() {
            return None;
        }
        let bases = second.as_ref().map(|b| mesh.chamfer_bases(&selected, number, b, f.swap, &selection.targets.bases)).unwrap_or_default();
        Some(Trial { mesh, selection, bases, size, second })
    }

    pub(in crate::app) fn edge_finish_guides(&self) -> Vec<[Vec3; 2]> {
        let Some(t) = self.finish_trial() else { return Vec::new() };
        t.mesh.chamfer_guides(&t.bases)
    }

    fn preview_params(&self) -> Option<(&'static str, Json)> {
        let d = &self.docs[self.active];
        let f = d.edge_finish.as_ref()?;
        let trial = self.finish_trial()?;
        let (command, mut params) = if let Some(edit) = &f.edit {
            ("edit", json!({"name":edit.feature,"edge":"","face":"","second":null,"angle_deg":null,"base_faces":{}}))
        } else {
            ("add", json!({"name":d.model.as_ref()?.edge_base.next_name,"op":"edge_finish","inputs":[trial.selection.body]}))
        };
        params["mode"] = json!(f.mode);
        params["size"] = trial.size;
        if let Some(b) = trial.second {
            params[if b.angle { "angle_deg" } else { "second" }] = b.value;
            params["base_faces"] = Json::Object(trial.bases.iter().map(|(e, f)| (format!("{e:?}"), json!(format!("{f:?}")))).collect());
        }
        Some((command, trial.selection.targets.write(params)))
    }

    fn edge_finish_apply(&mut self, command: &'static str, params: Json) {
        if let Some(f) = self.docs[self.active].edge_finish.as_mut().filter(|f| !f.applying)
            && f.sent.as_ref().is_some_and(|(c, p)| *c == command && *p == params)
        {
            f.applying = true;
            self.send(Request::ApplyEdgeFinish(command, params));
        }
    }

    fn edge_finish_preview(&mut self) {
        if self.docs[self.active].edge_finish.as_ref().is_none_or(|f| f.applying) {
            return;
        }
        let params = self.preview_params();
        if let Some(f) = &mut self.docs[self.active].edge_finish
            && f.sent != params
        {
            f.sent.clone_from(&params);
            self.send(Request::Preview(params));
        }
    }

    /// Nearest visible candidate within mouse reach, in screen points. Check depth at the
    /// nearest point on the edge so a back edge crossing a visible face cannot take the click.
    /// Else the flat cap under the cursor, by its corners.
    fn edge_finish_at(&self, rect: egui::Rect, cursor: egui::Pos2) -> Option<EdgeHover> {
        // Pick on the bodies before the rounding preview.
        self.edge_target_at(rect, cursor, self.edge_finish_meshes()?, EdgeTargets::CornersAndFaces)
    }

    pub(in crate::app) fn edge_target_at(
        &self,
        rect: egui::Rect,
        cursor: egui::Pos2,
        base: &[Arc<BodyMesh>],
        targets: EdgeTargets,
    ) -> Option<EdgeHover> {
        let m = self.docs[self.active].model.as_ref()?;
        let half = rect.size() * 0.5;
        if half.x <= 0.0 || half.y <= 0.0 {
            return None;
        }
        let (anchor, radius) = sphere(&m.scene);
        let aspect = f64::from(half.x / half.y);
        let (vp, _) = self.docs[self.active].camera.matrices(anchor, aspect, radius);
        let near = |ends: [Vec3; 2], normals: Option<[Vec3; 2]>| {
            let clips = ends.map(|p| crate::camera::clip(&vp, p - anchor));
            if clips.iter().any(|p| p[3] <= 0.0) {
                return None;
            }
            let [a, b] = clips.map(|p| in_rect(p, rect));
            let line = b - a;
            let length = line.length_sq();
            if length == 0.0 {
                return None;
            }
            let t = ((cursor - a).dot(line) / length).clamp(0.0, 1.0);
            let point = a + line * t;
            let distance = point.distance(cursor);
            if distance >= 6.0 {
                return None;
            }
            let at = point - rect.center();
            let (origin, direction) = self.docs[self.active].camera.ray(f64::from(at.x / half.x), f64::from(-at.y / half.y), aspect, anchor, radius);
            if normals.is_some_and(|normals| normals.iter().all(|n| n.dot(direction) >= 0.0)) {
                return None;
            }
            // Recover the point on the world-space edge from its screen interpolation.
            let start = f64::from((1.0 - t) / clips[0][3]);
            let end = f64::from(t / clips[1][3]);
            let p = ends[0] + (ends[1] - ends[0]) * (end / (start + end));
            let depth = (p - origin).dot(direction);
            // The screen projection rounded its matrix to f32.
            let rounding = 32.0 * f64::from(f32::EPSILON) * radius.max(depth);
            if Scene::pick_in(base, origin, direction).is_some_and(|hit| hit.distance + rounding < depth) {
                return None;
            }
            Some((distance, depth))
        };
        let nearest = |a: &(usize, TopoId, [Vec3; 2], (f32, f64)), b: &(usize, TopoId, [Vec3; 2], (f32, f64))| {
            a.3.0.total_cmp(&b.3.0).then_with(|| a.3.1.total_cmp(&b.3.1))
        };
        if matches!(targets, EdgeTargets::Visible) {
            return base
                .iter()
                .enumerate()
                .flat_map(|(body, mesh)| {
                    mesh.edge_ranges.iter().flat_map(move |(&id, range)| {
                        mesh.edges[range.clone()].iter().filter_map(move |&ends| Some((body, id, ends, near(ends, None)?)))
                    })
                })
                .min_by(nearest)
                .map(|(body, id, ends, _)| EdgeHover::Edge { body, id, ends, base: None });
        }
        let include_faces = matches!(targets, EdgeTargets::CornersAndFaces);
        let edge = base
            .iter()
            .enumerate()
            .flat_map(|(body, mesh)| {
                let extra = if include_faces { &[][..] } else { &mesh.reference_edges };
                mesh.finish_edges.iter().chain(extra).filter_map(move |edge| Some((body, edge.id, edge.ends, near(edge.ends, Some(edge.normals))?)))
            })
            .min_by(nearest);
        let at = cursor - rect.center();
        let (origin, direction) = self.docs[self.active].camera.ray(f64::from(at.x / half.x), f64::from(-at.y / half.y), aspect, anchor, radius);
        if let Some((body, id, ends, _)) = edge {
            let face = if include_faces {
                Scene::pick_in(base, origin, direction)
                    .filter(|hit| hit.body == body && base[body].finish_edges.iter().any(|edge| edge.id == id && edge.faces.contains(&hit.face)))
                    .map(|hit| hit.face)
            } else {
                None
            };
            return Some(EdgeHover::Edge { body, id, ends, base: face });
        }
        if !include_faces {
            return None;
        }
        let hit = Scene::pick_in(base, origin, direction)?;
        let mesh = base.get(hit.body)?;
        let corners = mesh.finish_edges_of.get(&hit.face).filter(|corners| !corners.is_empty())?;
        Some(EdgeHover::Face { body: hit.body, id: hit.face, edges: corners.iter().map(|&i| mesh.finish_edges[i].ends).collect() })
    }

    fn edge_finish_keys(&mut self, ctx: &egui::Context) {
        let Some(f) = self.docs[self.active].edge_finish.as_ref() else { return };
        if f.edit.is_none() && f.field.is_none() && ctx.text_edit_focused() {
            return;
        }
        let input = self.finish_input();
        let pair = matches!(input, Some((_, Some(_))));
        let switching = f.field.is_none();
        let (swap, tab, up, down) = ctx.input_mut(|i| {
            let mut swap = false;
            if pair {
                let space = i.consume_key(egui::Modifiers::NONE, egui::Key::Space);
                let mirror = self.keys.get(Act::Mirror).filter(|key| crate::actions::pressed(i, key));
                swap = space || mirror.is_some();
                if swap {
                    i.events.retain(|e| {
                        !matches!(e,egui::Event::Text(s) if (space && s==" ") ||
                        mirror.is_some_and(|key|s.eq_ignore_ascii_case(key.logical_key.name())))
                    });
                }
            }
            (
                swap,
                switching && i.consume_key(egui::Modifiers::NONE, egui::Key::Tab),
                switching && i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                switching && i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
            )
        });
        let Some(f) = self.docs[self.active].edge_finish.as_mut() else { return };
        f.swap ^= swap;
        if tab {
            f.toggle(input.as_ref());
        }
        if up || down {
            let current = input.map(|((_, first), second)| (first, second.as_ref().map(Dimension::from_input)));
            let next = match f.mode {
                EdgeMode::Chamfer => crate::presets::step(&self.chamfer_presets, current, up),
                EdgeMode::Fillet => crate::draw::preset_step(&self.fillet_presets, current.map_or(f64::NAN, |p| p.0), up).map(|r| (r, None)),
            };
            if let Some((a, b)) = next {
                f.text = b.map_or_else(|| a.to_string(), |b| format!("{a}×{}", b.label()));
            }
        }
    }

    /// Enter keeps the typed size, then Enter on the preview commits it.
    pub(in crate::app) fn edge_finish_ui(&mut self, ctx: &egui::Context) {
        if self.docs[self.active].edge_finish.as_ref().is_none_or(|f| f.applying) {
            return;
        }
        self.edge_finish_keys(ctx);
        if self.docs[self.active].edge_finish.as_ref().is_some_and(|f| f.edit.is_some()) {
            self.edge_finish_edit_window(ctx);
            self.edge_finish_preview();
            return;
        }
        let typing = ctx.text_edit_focused();
        let invalid = self.docs[self.active].edge_finish.as_ref().is_some_and(|f| f.field.is_some()) && self.finish_input().is_none();
        if let Some(text) = self.docs[self.active].edge_finish.as_mut().and_then(|f| f.field.as_mut()) {
            let mut done = (false, false);
            egui::Area::new(egui::Id::new("datum_edge_finish_field"))
                .fixed_pos(ctx.input(|i| i.pointer.latest_pos().unwrap_or_default()) + egui::vec2(14.0, 14.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    let field = egui::TextEdit::singleline(text).id(egui::Id::new("datum_edge_finish_text")).desired_width(140.0).show(ui);
                    field.response.request_focus();
                    if invalid {
                        ui.colored_label(ui.visuals().error_fg_color, self.i18n.t("edge-finish-invalid", "Check the dimensions and expressions"));
                    }
                    done = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
                });
            let (enter, escape) = done;
            if escape || (enter && self.finish_input().is_some()) {
                let Some(form) = self.docs[self.active].edge_finish.as_mut() else { return };
                let text = form.field.take();
                if !escape && let Some(text) = text {
                    form.text = text;
                }
            }
        } else if !typing {
            let (escape, enter) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
            if escape {
                self.close_edge_finish();
                return;
            }
            let first = ctx.input(|i| i.events.iter().find_map(|e| if let egui::Event::Text(t) = e { Some(t.clone()) } else { None }));
            if let Some(t) = first.filter(|t| t.starts_with(|c: char| c.is_ascii_digit() || c == '.' || c == '-'))
                && let Some(form) = self.docs[self.active].edge_finish.as_mut()
            {
                form.field = Some(t);
            } else if enter && let Some((command, params)) = self.preview_params() {
                self.edge_finish_preview();
                self.edge_finish_apply(command, params);
            }
        }
        self.edge_finish_preview();
    }

    /// A number as typed, as it stands with the model's parameters.
    fn resolved(&self, value: &Json) -> f64 {
        serde_json::from_value::<Num>(value.clone())
            .ok()
            .and_then(|n| {
                n.resolve(&|name: &str| {
                    self.docs[self.active]
                        .model
                        .as_ref()
                        .and_then(|m| m.inspect["parameters"][name]["value"].as_f64())
                        .ok_or_else(|| ExprError::Unknown(name.into()))
                })
                .ok()
            })
            .unwrap_or(f64::NAN)
    }

    /// The window that edits a finished set from the tree: its corners or caps, the size and
    /// the mode, and clicks on the part to take targets in or out.
    fn edge_finish_edit_window(&mut self, ctx: &egui::Context) {
        let selected = self.edge_finish_selection().map_or(0, |lines| lines.len());
        let before = self.preview_params().map(|(_, params)| params);
        let input = self.finish_input();
        let d = &mut self.docs[self.active];
        let preview = before.as_ref().and_then(|p| d.model.as_ref()?.preview.as_ref().filter(|(q, _)| q == p).map(|(_, r)| r));
        let ready = preview.is_some_and(Result::is_ok);
        let enter = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let mut accept = false;
        let mut cancel = false;
        if let Some(f) = &mut d.edge_finish {
            let Some(edit) = &mut f.edit else { return };
            let fresh = std::mem::take(&mut edit.fresh);
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
            egui::Window::new(self.i18n.label(Act::EdgeFinish))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_TOP, [0.0, 60.0])
                .show(ctx, |ui| {
                    if let Some(selection) = &f.selection {
                        ui.label(&selection.body);
                    }
                    ui.label(self.i18n.f("edge-finish-corners", "Corners: { $n }", &[("n", &selected.to_string())]));
                    ui.label(self.i18n.t("edge-finish-toggle", "Shift/Ctrl + click to add or remove a corner or cap"));
                    ui.horizontal(|ui| {
                        let mut mode = f.mode;
                        ui.selectable_value(&mut mode, EdgeMode::Fillet, self.i18n.t("edge-finish-fillet", "Fillet"));
                        ui.selectable_value(&mut mode, EdgeMode::Chamfer, self.i18n.t("edge-finish-chamfer", "Chamfer"));
                        if mode != f.mode {
                            f.toggle(input.as_ref());
                        }
                    });
                    ui.horizontal(|ui| {
                        let label = match f.mode {
                            EdgeMode::Fillet => self.i18n.t("edge-finish-radius", "Radius, mm"),
                            EdgeMode::Chamfer => self.i18n.t("edge-finish-size", "Chamfer (2×5 or 2×30d)"),
                        };
                        ui.label(label);
                        let mut field = egui::TextEdit::singleline(&mut f.text).desired_width(130.0).show(ui);
                        if fresh {
                            field.response.request_focus();
                            let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(f.text.chars().count()));
                            field.state.cursor.set_char_range(Some(all));
                            field.state.store(ctx, field.response.id);
                        }
                    });
                    if f.mode == EdgeMode::Chamfer
                        && matches!(input, Some((_, Some(_))))
                        && ui.button(self.i18n.t("edge-finish-swap", "Swap sides (Space)")).clicked()
                    {
                        f.swap = !f.swap;
                    }
                    if input.is_none() {
                        ui.colored_label(ui.visuals().error_fg_color, self.i18n.t("edge-finish-invalid", "Check the dimensions and expressions"));
                    }
                    if let Some(Err(why)) = preview {
                        ui.colored_label(ui.visuals().error_fg_color, why);
                    }
                    ui.horizontal(|ui| {
                        accept = ui.add_enabled(ready, egui::Button::new(self.i18n.t("ok", "OK"))).clicked();
                        cancel |= ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                    });
                });
        }
        let after = self.preview_params().map(|(_, params)| params);
        if cancel {
            self.close_edge_finish();
        } else if (accept || enter)
            && after == before
            && let Some(after) = after
        {
            self.edge_finish_preview();
            self.edge_finish_apply("edit", after);
        }
    }

    /// The hint by the cursor, the presets beside it, and a preview that refused, under them.
    pub(in crate::app) fn edge_finish_hints(&self, ui: &egui::Ui, painter: &egui::Painter, cursor: egui::Pos2) {
        let Some(f) = self.docs[self.active].edge_finish.as_ref() else { return };
        if f.edit.is_some() || f.field.is_some() {
            return;
        }
        let size = self.finish_input();
        crate::draw::size_hint(
            &self.i18n,
            painter,
            cursor,
            size.as_ref().map(|((_, v), b)| (*v, b.as_ref())),
            f.mode == EdgeMode::Chamfer,
            self.chamfer_presets.iter().copied(),
            &self.fillet_presets,
        );
        if let Some(why) = self.docs[self.active].model.as_ref().and_then(|m| m.preview.as_ref()).and_then(|(_, r)| r.as_ref().err()) {
            painter.text(cursor + egui::vec2(12.0, 48.0), egui::Align2::LEFT_TOP, why, egui::FontId::proportional(13.0), ui.visuals().error_fg_color);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::app::tests::viewer;

    fn worker_viewer() -> Viewer {
        let (mut v, _) = viewer("parametric.json");
        let (requests, inbox) = channel();
        let (outbox, models) = channel();
        v.docs[v.active].requests = requests;
        v.docs[v.active].models = models;
        v.docs[v.active].model = None;
        std::thread::spawn(move || crate::app::worker(inbox, outbox, egui::Context::default()));
        let model: Json = serde_json::from_str(include_str!("../../../../../tests/models/edge-finish-set.json")).unwrap();
        for feature in &model["features"].as_array().unwrap()[..2] {
            v.send(Request::Command("add", feature.clone()));
        }
        wait_for(&mut v, |v| v.docs[v.active].model.as_ref().is_some_and(|m| m.bodies == ["box"]));
        v
    }

    fn wait_for(v: &mut Viewer, ready: impl Fn(&Viewer) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            v.receive();
            if ready(v) {
                return;
            }
            assert!(Instant::now() < until, "worker did not reach the expected state");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn hover_corner(v: &mut Viewer, x: f64, y: f64) -> TopoId {
        let mesh = &v.edge_finish_meshes().unwrap()[0];
        let edge = *mesh.finish_edges.iter().find(|e| e.ends.iter().all(|p| p.x == x && p.y == y)).unwrap();
        v.docs[v.active].edge_hover = Some(EdgeHover::Edge { body: 0, id: edge.id, ends: edge.ends, base: None });
        edge.id
    }

    fn preview(v: &mut Viewer) -> Json {
        let (_, params) = v.preview_params().unwrap();
        v.edge_finish_preview();
        wait_for(v, |v| v.docs[v.active].model.as_ref().and_then(|m| m.preview.as_ref()).is_some_and(|(p, result)| p == &params && result.is_ok()));
        params
    }

    fn press_enter(v: Viewer) -> Viewer {
        key(v, egui::Key::Enter)
    }

    fn key(v: Viewer, key: egui::Key) -> Viewer {
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(|ui, v: &mut Viewer| v.edge_finish_ui(ui.ctx()), v);
        h.key_press(key);
        h.run();
        h.into_state()
    }

    fn type_size(v: Viewer, text: &str) -> Viewer {
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(|ui, v: &mut Viewer| v.edge_finish_ui(ui.ctx()), v);
        h.event(egui::Event::Text(text.into()));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        h.into_state()
    }

    #[test]
    fn asymmetric_chamfer_keeps_its_base_through_preview_and_edit() {
        let mut v = worker_viewer();
        v.open_edge_finish();
        v = key(v, egui::Key::Tab);
        v = type_size(v, "2x30d");
        let id = hover_corner(&mut v, 20., 0.);
        let faces = v.edge_finish_meshes().unwrap()[0].finish_edges.iter().find(|e| e.id == id).unwrap().faces;
        if let Some(EdgeHover::Edge { base, .. }) = &mut v.docs[v.active].edge_hover {
            *base = Some(faces[0]);
        }
        v.edge_finish_click(false);
        let edge = format!("{id:?}");
        let first = preview(&mut v);
        assert_eq!(first["angle_deg"], json!(30.));
        assert_eq!(first["base_faces"][&edge], format!("{:?}", faces[0]));
        assert_eq!(v.edge_finish_guides().len(), 2);
        v = key(v, egui::Key::M);
        let swapped = preview(&mut v);
        assert_eq!(swapped["base_faces"][&edge], format!("{:?}", faces[1]));
        v = key(v, egui::Key::Space);
        assert_eq!(preview(&mut v), first);
        v = press_enter(v);
        wait_for(&mut v, |v| v.docs[v.active].model.as_ref().is_some_and(|m| m.edge_base.bodies == ["edge_finish1"]));
        let feature = v.docs[v.active].model.as_ref().unwrap().inspect["features"].as_array().unwrap().last().unwrap();
        let name = "edge_finish1".to_string();
        v.docs[v.active].edge_finish = Some(EdgeFinishForm::editing(name.clone(), feature));
        v.send(Request::Using(Some(name)));
        wait_for(&mut v, |v| v.edge_finish_meshes().is_some());
        assert_eq!(v.docs[v.active].edge_finish.as_ref().unwrap().text, "2×30°");
        v.docs[v.active].edge_finish.as_mut().unwrap().text = "2x5".into();
        let edit = preview(&mut v);
        assert_eq!(edit["base_faces"], first["base_faces"]);
        assert_eq!(edit["second"], json!(5.));
        assert!(edit["angle_deg"].is_null());
        v.docs[v.active].edge_finish.as_mut().unwrap().text = "2".into();
        let equal = preview(&mut v);
        assert_eq!(equal["base_faces"], json!({}));
        assert!(equal["angle_deg"].is_null() && equal["second"].is_null());
    }

    #[test]
    fn edge_presets_and_tab_keep_the_complete_pair() {
        let mut v = worker_viewer();
        v.open_edge_finish();
        v.chamfer_presets = vec![(2., Some(Dimension::Length(4.))), (2., Some(Dimension::Angle(30.)))];
        v = key(v, egui::Key::Tab);
        hover_corner(&mut v, 0., 0.);
        for (arrow, property, value) in
            [(egui::Key::ArrowUp, "second", 4.), (egui::Key::ArrowUp, "angle_deg", 30.), (egui::Key::ArrowDown, "second", 4.)]
        {
            v = key(v, arrow);
            assert_eq!(v.preview_params().unwrap().1[property], json!(value));
        }
        v = type_size(v, "2+1x60/2d");
        let pair = v.preview_params().unwrap().1;
        assert_eq!(pair["size"], "2+1");
        assert_eq!(pair["angle_deg"], "60/2");
        v = key(v, egui::Key::Tab);
        let fillet = v.preview_params().unwrap().1;
        assert_eq!(fillet["mode"], "fillet");
        assert_eq!(fillet["size"], "2+1");
        assert!(fillet.get("base_faces").is_none());
        v = key(v, egui::Key::Tab);
        assert_eq!(v.preview_params().unwrap().1, pair);
    }

    #[test]
    fn the_worker_keeps_the_pick_stable_and_chains_two_radii() {
        let mut v = worker_viewer();
        v.open_edge_finish();
        v = type_size(v, "1.2");
        let first = hover_corner(&mut v, 20.0, 0.0);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
        {
            let d = &mut v.docs[v.active];
            d.camera.fit(d.model.as_ref().unwrap().scene.bounds, 1.5);
        }
        let cursor = {
            let (anchor, radius) = sphere(&v.docs[v.active].model.as_ref().unwrap().scene);
            let (vp, _) = v.docs[v.active].camera.matrices(anchor, 1.5, radius);
            in_rect(crate::camera::clip(&vp, Vec3::new(20.0, 0.0, 5.0) - anchor), rect)
        };
        v.docs[v.active].edge_hover = v.edge_finish_at(rect, cursor);
        assert!(matches!(v.docs[v.active].edge_hover, Some(EdgeHover::Edge { id, .. }) if id == first));
        let add = preview(&mut v);
        let model = v.docs[v.active].model.as_ref().unwrap();
        assert_eq!(model.bodies, ["edge_finish1"]);
        assert_eq!(model.edge_base.bodies, ["box"]);
        assert!(!model.inspect["features"].as_array().unwrap().iter().any(|f| f["name"] == "edge_finish1"));
        assert!(!model.scene.bodies[0].finish_edges.iter().any(|e| e.id == first));
        v.docs[v.active].edge_hover = v.edge_finish_at(rect, cursor);
        assert!(matches!(v.docs[v.active].edge_hover, Some(EdgeHover::Edge { id, .. }) if id == first));
        for _ in 0..3 {
            assert_eq!(v.preview_params(), Some(("add", add.clone())));
            v.edge_finish_preview();
            assert!(!v.docs[v.active].busy);
        }
        v = press_enter(v);
        wait_for(&mut v, |v| v.docs[v.active].model.as_ref().is_some_and(|m| m.edge_base.bodies == ["edge_finish1"]));
        assert!(v.docs[v.active].model.as_ref().unwrap().preview.is_none());

        v = type_size(v, "2");
        let other = hover_corner(&mut v, 0.0, 0.0);
        assert_ne!(other, first);
        let add = preview(&mut v);
        assert_eq!(add["inputs"], json!(["edge_finish1"]));
        assert_eq!(add["name"], "edge_finish2");
        v = press_enter(v);
        wait_for(&mut v, |v| v.docs[v.active].model.as_ref().is_some_and(|m| m.edge_base.bodies == ["edge_finish2"]));
        let model = v.docs[v.active].model.as_ref().unwrap();
        assert_eq!(model.scene.bodies.len(), 1);
        assert!(model.preview.is_none());
        let features = model.inspect["features"].as_array().unwrap();
        assert_eq!(features.iter().filter(|f| f["op"] == "edge_finish").count(), 2);
        assert_eq!(features.last().unwrap()["inputs"], json!(["edge_finish1"]));
        assert!(!model.scene.bodies[0].finish_edges.iter().any(|e| e.id == other || e.id == first));

        let name = "edge_finish2".to_string();
        v.docs[v.active].edge_finish = Some(EdgeFinishForm::editing(name.clone(), features.last().unwrap()));
        v.send(Request::Using(Some(name)));
        wait_for(&mut v, |v| v.edge_finish_meshes().is_some());
        assert_eq!(hover_corner(&mut v, 0.0, 0.0), other, "editing keeps the second feature's actual input");
    }

    #[test]
    fn cap_chamfer_matches_the_long_side_and_swaps_all_corners() {
        let mut v = worker_viewer();
        v.open_edge_finish();
        v = key(v, egui::Key::Tab);
        v = type_size(v, "2x5");
        let mesh = &v.edge_finish_meshes().unwrap()[0];
        let (&id, corners) = mesh
            .finish_edges_of
            .iter()
            .find(|(_, corners)| {
                corners.len() == 4
                    && corners.iter().all(|&ix| {
                        let [a, b] = mesh.finish_edges[ix].ends;
                        a.x == b.x && a.y == b.y
                    })
            })
            .unwrap();
        v.docs[v.active].edge_hover = Some(EdgeHover::Face { body: 0, id, edges: corners.iter().map(|&ix| mesh.finish_edges[ix].ends).collect() });
        v.edge_finish_click(false);
        for swapped in [false, true] {
            let p = preview(&mut v);
            assert_eq!(p["base_faces"].as_object().unwrap().len(), 4);
            let guides = v.edge_finish_guides();
            assert_eq!(guides.len(), 8);
            for [a, b] in guides {
                assert_eq!(a.x != b.x, swapped);
                assert_eq!(a.y != b.y, !swapped);
            }
            v = key(v, egui::Key::M);
        }
    }

    #[test]
    fn a_face_selection_can_drop_one_corner_and_restore_it_in_edit() {
        let mut v = worker_viewer();
        v.open_edge_finish();
        v.docs[v.active].edge_finish.as_mut().unwrap().text = "1.2".into();
        let mesh = &v.edge_finish_meshes().unwrap()[0];
        let (face, corners) = mesh
            .finish_edges_of
            .iter()
            .find(|(_, corners)| {
                corners.len() == 4
                    && corners.iter().all(|&ix| {
                        let [a, b] = mesh.finish_edges[ix].ends;
                        a.x == b.x && a.y == b.y
                    })
            })
            .unwrap();
        v.docs[v.active].edge_hover =
            Some(EdgeHover::Face { body: 0, id: *face, edges: corners.iter().map(|&ix| mesh.finish_edges[ix].ends).collect() });
        v.edge_finish_click(false);
        assert_eq!(v.edge_finish_selection().unwrap().len(), 4);
        let excluded = hover_corner(&mut v, 0.0, 0.0);
        v.edge_finish_click(true);
        assert_eq!(v.edge_finish_selection().unwrap().len(), 3);
        v.docs[v.active].edge_hover = None;
        let params = preview(&mut v);
        assert_eq!(params["exclude_edges"], json!([format!("{excluded:?}")]));
        assert_eq!(params["faces"].as_array().unwrap().len(), 1);
        assert!(v.docs[v.active].model.as_ref().unwrap().inspect["features"].as_array().unwrap().iter().all(|f| f["op"] != "edge_finish"));
        v = press_enter(v);
        wait_for(&mut v, |v| v.docs[v.active].model.as_ref().is_some_and(|m| m.edge_base.bodies == ["edge_finish1"]));

        let name = "edge_finish1".to_string();
        let feature = v.docs[v.active].model.as_ref().unwrap().inspect["features"].as_array().unwrap().last().unwrap();
        v.docs[v.active].edge_finish = Some(EdgeFinishForm::editing(name.clone(), feature));
        v.send(Request::Using(Some(name.clone())));
        wait_for(&mut v, |v| v.edge_finish_meshes().is_some());
        assert_eq!(v.edge_finish_selection().unwrap().len(), 3);
        assert_eq!(hover_corner(&mut v, 0.0, 0.0), excluded);
        v.edge_finish_click(false);
        assert_eq!(v.edge_finish_selection().unwrap().len(), 3);
        v.edge_finish_click(true);
        assert_eq!(v.edge_finish_selection().unwrap().len(), 4);
        let edit = preview(&mut v);
        assert_eq!(edit["exclude_edges"], json!([]));
        v = press_enter(v);
        wait_for(&mut v, |v| v.docs[v.active].edge_finish.is_none());
        assert!(v.docs[v.active].model.as_ref().unwrap().preview.is_none());
        assert_eq!(v.docs[v.active].model.as_ref().unwrap().bodies, [name]);
    }
}
