//! Pointer placement of a library stamp. Each hover tries the same model command as the drop.

use super::{EdgeBase, PlacementParameters, Request, Viewer, free_feature_name, on_screen, sphere};
use crate::camera::Camera;
use crate::icons::{self, Icon};
use crate::scene::{Hit, Scene};
use datum_math::Vec3;
use egui::{Color32, Key, Modifiers, Pos2, Rect, Ui};
use serde_json::{Map, Value as Json, json};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Drag,
    Aim,
    Fixed,
}

pub(super) struct StampPlacement {
    part: Arc<Json>,
    name: String,
    base: Arc<EdgeBase>,
    anchor: Vec3,
    radius: f64,
    stage: Stage,
    quarter_turn: u8,
    mirrored: bool,
    names: Vec<String>,
    preset: Option<String>,
    answers: Map<String, Json>,
    asking: usize,
    text: Option<String>,
    preview: Option<Json>,
    target: Option<Target>,
}

struct Target {
    hit: Hit,
    at: [f64; 2],
    position: Vec3,
    snap: Option<(String, String, Vec3)>,
}

impl StampPlacement {
    fn target(&self, camera: &Camera, rect: Rect, cursor: Pos2) -> Option<Target> {
        let aspect = f64::from(rect.width() / rect.height().max(1.0));
        let offset = cursor - rect.center();
        let x = f64::from(2.0 * offset.x / rect.width().max(1.0));
        let y = f64::from(-2.0 * offset.y / rect.height().max(1.0));
        let (origin, dir) = camera.ray(x, y, aspect, self.anchor, self.radius);
        let hit = Scene::pick_in(&self.base.meshes, origin, dir)?;
        let body = self.base.stamp_bodies.get(&hit.body)?.body()?;
        let plane = datum_ops::face_plane(body, &format!("{:?}", hit.face)).ok()?;
        let [o, x, y, _] = plane.axes().ok()?;
        let p = origin + dir * hit.distance - o;
        let (vp, _) = camera.matrices(self.anchor, aspect, self.radius);
        let held = self
            .target
            .as_ref()
            .filter(|target| (target.hit.body, target.hit.face) == (hit.body, hit.face))
            .and_then(|target| target.snap.as_ref())
            .filter(|(_, _, p)| on_screen(&vp, *p - self.anchor, rect).is_some_and(|at| at.distance(cursor) <= 14.0))
            .cloned();
        let snap = held.or_else(|| {
            self.base
                .stamp_sketches
                .iter()
                .filter_map(|(name, value)| Some((name, value.sketch()?)))
                .filter(|(_, sketch)| sketch.face == Some(hit.face) && sketch.developed.is_none())
                .flat_map(|(name, sketch)| {
                    let [o, x, y, _] = sketch.frame;
                    sketch
                        .solved
                        .points
                        .iter()
                        .filter(|(point, _)| point.as_str() != datum_ops::ORIGIN)
                        .map(move |(point, p)| (name, point, o + x * p.x + y * p.y))
                })
                .filter_map(|(name, point, p)| Some((name, point, p, on_screen(&vp, p - self.anchor, rect)?.distance(cursor))))
                .filter(|(_, _, _, distance)| *distance <= 8.0)
                .min_by(|a, b| a.3.total_cmp(&b.3))
                .map(|(name, point, p, _)| (name.clone(), point.clone(), p))
        });
        Some(Target { hit, at: [p.dot(x), p.dot(y)], position: o + p, snap })
    }

    fn params(&self, target: &Target) -> Json {
        let mut params = json!({
            "name": self.name,
            "body": self.base.bodies[target.hit.body],
            "face": format!("{:?}", target.hit.face),
            "part": self.part.as_ref(),
            "quarter_turn": self.quarter_turn,
            "mirrored": self.mirrored,
        });
        if let Some(preset) = &self.preset {
            params["preset"] = json!(preset);
        }
        if !self.answers.is_empty() {
            params["values"] = json!(self.answers);
        }
        if let Some((sketch, point, _)) = &target.snap {
            params["sketch"] = json!(sketch);
            params["point"] = json!(point);
        } else {
            params["at"] = json!(target.at);
        }
        params
    }
}

impl Viewer {
    pub(super) fn start_stamp_placement(&mut self, entry: Json, drag: bool) {
        let doc = &self.docs[self.active];
        let Some(model) = doc.model.as_ref() else { return };
        if doc.sketch.is_some() || model.preview.is_some() || self.keeping.is_some() {
            return;
        }
        let (anchor, radius) = sphere(&model.scene);
        let names = datum_model::library::parameter_names(&entry).unwrap_or_default();
        self.stamp_placement = Some(StampPlacement {
            part: Arc::new(entry),
            name: free_feature_name(&model.edge_base.inspect, "stamp"),
            base: model.edge_base.clone(),
            anchor,
            radius,
            stage: if drag { Stage::Drag } else { Stage::Aim },
            quarter_turn: 0,
            mirrored: false,
            names,
            preset: None,
            answers: Map::new(),
            asking: 0,
            text: None,
            preview: None,
            target: None,
        });
    }

    pub(super) fn cancel_stamp_placement(&mut self) {
        if self.stamp_placement.take().is_some_and(|stamp| stamp.preview.is_some()) {
            self.send(Request::Preview(None));
        }
    }

    pub(super) fn stamp_keys(&mut self, ui: &Ui) -> bool {
        let Some(stamp) = &mut self.stamp_placement else { return false };
        let pressed = |key| ui.input_mut(|input| input.consume_key(Modifiers::NONE, key));
        if pressed(Key::Escape) {
            self.cancel_stamp_placement();
        } else {
            if stamp.stage != Stage::Fixed || stamp.names.is_empty() {
                let left = u8::from(pressed(Key::ArrowLeft));
                let right = u8::from(pressed(Key::ArrowRight));
                stamp.quarter_turn = (stamp.quarter_turn + 4 + left - right) % 4;
                stamp.mirrored ^= ui.input_mut(|input| {
                    let mut toggle = false;
                    input.events.retain(|event| {
                        if let egui::Event::Key { key, physical_key, pressed: true, repeat, modifiers } = event
                            && physical_key.unwrap_or(*key) == Key::M
                            && modifiers.matches_exact(Modifiers::NONE)
                        {
                            toggle ^= !repeat;
                            return false;
                        }
                        true
                    });
                    toggle
                });
            }
        }
        true
    }

    fn stamp_sizes(&mut self, ui: &Ui, rect: Rect) {
        let Some(stamp) = self.stamp_placement.as_mut().filter(|stamp| stamp.stage == Stage::Fixed && !stamp.names.is_empty()) else { return };
        let Some(target) = &stamp.target else { return };
        let camera = &self.docs[self.active].camera;
        let aspect = f64::from(rect.width() / rect.height().max(1.0));
        let (vp, _) = camera.matrices(stamp.anchor, aspect, stamp.radius);
        let world = target.snap.as_ref().map_or(target.position, |(_, _, p)| *p);
        let Some(pos) = on_screen(&vp, world - stamp.anchor, rect) else { return };
        let id = egui::Id::new("datum_stamp_field");
        egui::Area::new(id).fixed_pos(pos + egui::vec2(14.0, 14.0)).order(egui::Order::Foreground).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                let text = stamp
                    .text
                    .get_or_insert_with(|| crate::templates::asked(&stamp.part, stamp.preset.as_deref(), &stamp.answers, &stamp.names[stamp.asking]));
                if let Some(next) =
                    (PlacementParameters { element: &stamp.part, names: &stamp.names, preset: &mut stamp.preset, answers: &mut stamp.answers }).show(
                        ui,
                        id.with(stamp.asking),
                        stamp.asking,
                        text,
                        &self.i18n,
                    )
                {
                    stamp.asking = next;
                    stamp.text = None;
                }
                ui.horizontal(|ui| {
                    let left = self.i18n.t("stamp-rotate-left", "Rotate left by 90°");
                    if icons::button(ui, Icon::Undo, left, left, true).clicked() {
                        stamp.quarter_turn = (stamp.quarter_turn + 1) % 4;
                    }
                    let right = self.i18n.t("stamp-rotate-right", "Rotate right by 90°");
                    if icons::button(ui, Icon::Redo, right, right, true).clicked() {
                        stamp.quarter_turn = (stamp.quarter_turn + 3) % 4;
                    }
                    ui.checkbox(&mut stamp.mirrored, self.i18n.t("stamp-mirror", "Mirror"));
                });
            });
        });
    }

    pub(super) fn stamp_after_dock(&mut self, ui: &Ui) {
        if self.stamp_placement.as_ref().is_some_and(|stamp| stamp.stage == Stage::Drag)
            && ui.input(|input| input.pointer.button_released(egui::PointerButton::Primary))
        {
            self.cancel_stamp_placement();
        }
    }

    pub(super) fn stamp_pointer(&mut self, ui: &Ui, rect: Rect, response: &egui::Response) {
        let Some(stamp) = &mut self.stamp_placement else { return };
        let click = response.clicked_by(egui::PointerButton::Primary);
        let fixed = stamp.stage == Stage::Fixed;
        if !fixed {
            let cursor = ui.input(|input| input.pointer.latest_pos());
            stamp.target = cursor
                .filter(|&p| rect.contains(p) && ui.ctx().layer_id_at(p) == Some(ui.layer_id()))
                .and_then(|p| stamp.target(&self.docs[self.active].camera, rect, p));
            let choose = match stamp.stage {
                Stage::Drag => ui.input(|input| input.pointer.button_released(egui::PointerButton::Primary)),
                _ => click,
            };
            if choose {
                if stamp.target.is_some() {
                    stamp.stage = Stage::Fixed;
                } else if stamp.stage == Stage::Drag {
                    self.cancel_stamp_placement();
                    return;
                }
            }
        }
        self.stamp_sizes(ui, rect);
        if fixed && (click || ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))) {
            self.apply_fixed_stamp();
            return;
        }
        let Some(stamp) = &mut self.stamp_placement else { return };
        let params = stamp.target.as_ref().map(|target| stamp.params(target));
        if params != stamp.preview {
            stamp.preview.clone_from(&params);
            self.send(Request::Preview(params.map(|params| ("insert_stamp", params))));
        }
    }

    fn apply_fixed_stamp(&mut self) {
        let Some(stamp) = &self.stamp_placement else { return };
        let Some(target) = &stamp.target else { return };
        let params = stamp.params(target);
        if self.docs[self.active].model.as_ref().and_then(|m| m.preview.as_ref()).is_some_and(|(shown, result)| shown == &params && result.is_err()) {
            return;
        }
        self.stamp_placement = None;
        self.send(Request::ApplyStamp(params));
    }

    pub(super) fn paint_stamp_target(&self, painter: &egui::Painter, rect: Rect, matrix: &[f32; 16], anchor: Vec3) {
        let Some(stamp) = &self.stamp_placement else { return };
        let model = self.docs[self.active].model.as_ref();
        let failed = model
            .and_then(|model| model.preview.as_ref())
            .filter(|(params, _)| stamp.preview.as_ref() == Some(params))
            .and_then(|(_, result)| result.as_ref().err());
        let tint =
            if failed.is_some() { Color32::from_rgba_unmultiplied(195, 45, 45, 75) } else { Color32::from_rgba_unmultiplied(235, 110, 20, 65) };
        let project = |p| on_screen(matrix, p - anchor, rect);
        if let Some(target) = &stamp.target {
            if let Some((sketch, point, p)) = &target.snap {
                if let Some(p) = project(*p) {
                    let colour = tint.to_opaque();
                    painter.circle_filled(p, 3.0, colour);
                    painter.circle_stroke(p, 8.0, egui::Stroke::new(2.0, colour));
                    painter.text(
                        p + egui::vec2(11.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        format!("{sketch}.{point}"),
                        egui::FontId::proportional(13.0),
                        colour,
                    );
                }
            } else if let Some(mesh) = stamp.base.meshes.get(target.hit.body) {
                for triangle in mesh.triangles.iter().zip(&mesh.faces).filter(|(_, face)| **face == target.hit.face).map(|(t, _)| t) {
                    if let [Some(a), Some(b), Some(c)] = triangle.map(project) {
                        painter.add(egui::Shape::convex_polygon(vec![a, b, c], tint, egui::Stroke::NONE));
                    }
                }
            }
        }
        let hint = match stamp.stage {
            Stage::Drag => self.i18n.t("stamp-placement-drop", "Release to set the position · Esc Cancel"),
            Stage::Aim => self.i18n.t("stamp-placement-aim", "Click the sheet to set the position · Esc Cancel"),
            Stage::Fixed if !stamp.names.is_empty() => {
                self.i18n.t("stamp-placement-sizes", "Tab Next dimension · Enter or click to place · Esc Cancel")
            }
            Stage::Fixed => self.i18n.t("stamp-placement-hint", "Left / Right Rotate · M Mirror · Enter or click to place · Esc Cancel"),
        };
        if stamp.mirrored {
            painter.text(
                rect.center_bottom() - egui::vec2(0.0, 34.0),
                egui::Align2::CENTER_BOTTOM,
                self.i18n.t("stamp-placement-mirrored", "Mirror on"),
                egui::FontId::proportional(13.0),
                tint.to_opaque(),
            );
        }
        let text = failed.map_or(hint, String::as_str);
        painter.text(
            rect.center_bottom() - egui::vec2(0.0, 14.0),
            egui::Align2::CENTER_BOTTOM,
            text,
            egui::FontId::proportional(13.0),
            tint.to_opaque(),
        );
    }
}
